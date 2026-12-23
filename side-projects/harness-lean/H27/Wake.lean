import AgentKernel.MQ

/-! One enabled session, one fixed epoch, one source of persistent eligible work.
Ranks are strictly increasing here. An offer is a dispatch opportunity, not a
receipt. Older work has either been processed or fenced by an ordinary failure.
A hint is a responsibility to recheck, not a count of channel messages. -/
namespace H27.Wake

open AgentKernel

structure State where
  latest : Nat
  offered : Nat
  starts : Nat
  active : Bool
  hint : Bool
  deriving DecidableEq

def initial : State := ⟨0, 0, 0, false, false⟩

inductive Event where
  | arrive | notify | poll | finish | wait

def release (s : State) (recheck : Bool) : State :=
  if s.active then
    { s with active := false, hint := recheck && decide (s.offered < s.latest) }
  else s

def step (s : State) : Event → State
  | .arrive => { s with latest := s.latest + 1, hint := !s.active }
  | .notify => { s with hint := !s.active }
  | .poll =>
    if s.active = false ∧ s.hint = true ∧ s.offered < s.latest then
      { s with offered := s.latest, starts := s.starts + 1, active := true, hint := false }
    else { s with hint := false }
  | .finish => release s true
  | .wait => s

/-- Only a new eligible insertion creates a rank. A replay can still wake the listener. -/
def enqueue (s : State) (cell : MQ.Cell) (body : MQ.Body) (stamp : Nat) : State :=
  match (MQ.step cell (.enqueue body stamp)).2 with
  | .inserted => step s .arrive
  | .existing => step s .notify
  | _ => s

theorem insert_then_replay (s : State) (b : MQ.Body) (first again : Nat) :
    let cell := (MQ.step MQ.empty (.enqueue b first)).1
    enqueue (enqueue s MQ.empty b first) cell b again = step s .arrive := by
  change enqueue (step s .arrive) ⟨some ⟨b, first⟩, none⟩ b again = _
  unfold enqueue
  rw [MQ.existing]
  rfl

/-- Both activation sources use max, separately, within a fixed enable epoch. -/
def recordFailure (current snapshot : Nat) := max current snapshot

theorem old_failure (current snapshot fresh : Nat)
    (hc : current < fresh) (hs : snapshot < fresh) :
    current ≤ recordFailure current snapshot ∧
    snapshot ≤ recordFailure current snapshot ∧ recordFailure current snapshot < fresh := by
  unfold recordFailure
  omega

/-- Ranks compare the actual keys. A later insert alone does not imply a larger key. -/
def afterKey (t id oldT oldId : Nat) : Prop := oldT < t ∨ oldT = t ∧ oldId < id

theorem reversed_tie : ¬ afterKey 7 1 7 2 := by
  unfold afterKey
  decide

def Safe (s : State) : Prop :=
  s.starts ≤ s.offered ∧ s.offered ≤ s.latest ∧
    (s.active = false → s.offered < s.latest → s.hint = true)

theorem safe_step {s : State} (h : Safe s) (e : Event) : Safe (step s e) := by
  rcases h with ⟨hb, hl, hh⟩
  cases e
  · simp [Safe, step, hb]
    exact ⟨Nat.le.step hl, fun h _ => h⟩
  · simp [Safe, step, hb, hl]
    exact fun h _ => h
  · simp only [step]
    split
    · simp [Safe]; omega
    · rename_i denied
      exact ⟨hb, hl, fun ha hd => False.elim (denied ⟨ha, hh ha hd, hd⟩)⟩
  · simp only [step, release]
    split
    · simp [Safe, hb, hl]
    · exact ⟨hb, hl, hh⟩
  · exact ⟨hb, hl, hh⟩

theorem exit_race (s : State) (ha : s.active = true) (hl : s.offered ≤ s.latest) :
    step (step s .arrive) .finish = step (step s .finish) .arrive ∧
    (step (step s .arrive) .finish).hint = true := by
  simp [step, release, ha, Nat.lt_succ_of_le hl]

/-- The active attempt failed after a new arrival. Its captured rank is
the failure fence, and the tail check leaves a dispatch obligation. -/
theorem failure_race {s : State} {current : Nat} (ha : s.active = true)
    (hc : current ≤ s.offered) (hl : s.offered ≤ s.latest) :
    let late := step s .arrive
    let fence := recordFailure current s.offered
    fence = s.offered ∧ fence < late.latest ∧ (step late .finish).hint = true := by
  have newer : s.offered < (step s .arrive).latest := Nat.lt_succ_of_le hl
  exact ⟨Nat.max_eq_right hc, (old_failure _ _ _ (Nat.lt_of_le_of_lt hc newer) newer).2.2,
    (exit_race s ha hl).2⟩

/-- Reading the high watermark only at exit would fence the late arrival too. -/
theorem wrong_snapshot :
    let busy := step (step initial .arrive) .poll
    let late := step busy .arrive
    recordFailure 0 busy.offered < late.latest ∧
      ¬ recordFailure 0 late.latest < late.latest := by
  decide

theorem notify_idempotent (s : State) :
    step (step s .notify) .notify = step s .notify := rfl

theorem no_empty_start (s : State) (h : s.latest ≤ s.offered) (e : Event) :
    (step s e).starts = s.starts := by
  cases e <;> simp [step, release, Nat.not_lt_of_ge h] <;> split <;> rfl

theorem no_overlap (s : State) (h : s.active = true) (e : Event) :
    (step s e).starts = s.starts := by
  cases e <;> simp [step, release, h]

theorem monotone_step (s : State) (e : Event) :
    s.latest ≤ (step s e).latest ∧ s.offered ≤ (step s e).offered := by
  cases e <;> simp only [step, release] <;> try split
  all_goals simp <;> omega

abbrev Schedule := Nat → Event

def run (ev : Schedule) : Nat → State
  | 0 => initial
  | n + 1 => step (run ev n) (ev n)

theorem safe (ev : Schedule) (n : Nat) : Safe (run ev n) := by
  induction n with
  | zero => simp [Safe, run, initial]
  | succ n ih => exact safe_step ih (ev n)

theorem budget (ev : Schedule) (n : Nat) : (run ev n).starts ≤ (run ev n).latest :=
  Nat.le_trans (safe ev n).1 (safe ev n).2.1

theorem monotone (ev : Schedule) {n m : Nat} (h : n ≤ m) :
    (run ev n).latest ≤ (run ev m).latest ∧ (run ev n).offered ≤ (run ev m).offered := by
  induction h with
  | refl => exact ⟨Nat.le_refl _, Nat.le_refl _⟩
  | @step k _ ih =>
    have t := monotone_step (run ev k) (ev k)
    exact ⟨Nat.le_trans ih.1 t.1, Nat.le_trans ih.2 t.2⟩

/-- At most one new dispatch for the whole unchanged batch, with arbitrary
interleaved polls, exits, duplicate signals and stalls. -/
def Batch (s t : State) : Prop :=
  (t.starts = s.starts ∧ t.offered = s.offered) ∨
    (t.starts = s.starts + 1 ∧ t.offered = s.latest ∧ s.offered < s.latest)

theorem batch_step {s t : State} (h : Batch s t) (e : Event)
    (same : t.latest = s.latest) (next : (step t e).latest = s.latest) :
    Batch s (step t e) := by
  cases e with
  | arrive => simp [step, same] at next
  | poll =>
    simp only [step]
    split
    · rename_i ready
      rcases h with before | after
      · exact .inr ⟨by simp [before.1], same, by rw [← before.2, ← same]; exact ready.2.2⟩
      · have := ready.2.2
        omega
    · exact h
  | finish => simp only [step, release]; split <;> exact h
  | notify | wait => exact h

theorem one_batch (ev : Schedule) {n m : Nat} (h : n ≤ m)
    (same : (run ev m).latest = (run ev n).latest) : Batch (run ev n) (run ev m) := by
  induction h with
  | refl => exact .inl ⟨rfl, rfl⟩
  | @step k hk ih =>
    have lower := (monotone ev hk).1
    have upper := (monotone ev (Nat.le_succ k)).1
    have eq : (run ev k).latest = (run ev n).latest := by omega
    exact batch_step (ih eq) (ev k) eq same

theorem quiet (ev : Schedule) {n m : Nat} (h : n ≤ m)
    (empty : (run ev n).latest = (run ev n).offered)
    (same : (run ev m).latest = (run ev n).latest) :
    (run ev m).starts = (run ev n).starts := by
  rcases one_batch ev h same with before | after
  · exact before.1
  · omega

/-- Until the target gets an offer, the idle state cannot silently become busy. -/
theorem idle_or_offered (ev : Schedule) {n m rank : Nat} (h : n ≤ m)
    (ha : (run ev n).active = false) (hr : rank ≤ (run ev n).latest) :
    (run ev m).active = false ∨ rank ≤ (run ev m).offered := by
  induction h with
  | refl => exact .inl ha
  | @step k hk ih =>
    rcases ih with idle | covered
    · have bound := Nat.le_trans hr (monotone ev hk).1
      rw [run]
      cases ev k <;> simp [step, release, idle] <;> split <;> simp [idle, bound]
    · exact .inr (Nat.le_trans covered (monotone_step (run ev k) (ev k)).2)

def Fair (ev : Schedule) : Prop :=
  (∀ n, ∃ m, n ≤ m ∧ ev m = .finish) ∧ (∀ n, ∃ m, n ≤ m ∧ ev m = .poll)

/-- The fairness assumptions admit an infinite stream of accepted work. -/
theorem fair_stream : ∃ ev : Schedule, Fair ev ∧ ∀ n, ∃ m, n ≤ m ∧ ev m = .arrive := by
  let ev : Schedule := fun k =>
    if k % 3 = 0 then .arrive else if k % 3 = 1 then .poll else .finish
  refine ⟨ev, ⟨?_, ?_⟩, ?_⟩
  · intro n
    refine ⟨3*n + 2, by omega, ?_⟩
    simp [ev, show (3*n + 2) % 3 = 2 by omega]
  · intro n
    refine ⟨3*n + 1, by omega, ?_⟩
    simp [ev, show (3*n + 1) % 3 = 1 by omega]
  · intro n
    refine ⟨3*n, by omega, ?_⟩
    simp [ev]

theorem progress (ev : Schedule) (fair : Fair ev) (n : Nat) :
    ∃ m, n ≤ m ∧ (run ev n).latest ≤ (run ev m).offered := by
  obtain ⟨f, hf, ef⟩ := fair.1 n
  obtain ⟨p, hp, ep⟩ := fair.2 (f + 1)
  have hn : n ≤ f + 1 := Nat.le.step hf
  have idle : (run ev (f + 1)).active = false := by
    rw [run, ef]
    cases ha : (run ev f).active <;> simp [step, release, ha]
  have hr := (monotone ev hn).1
  have b := Nat.le_trans hn hp
  by_cases done : (run ev n).latest ≤ (run ev p).offered
  · exact ⟨p, b, done⟩
  have a := (idle_or_offered ev hp idle hr).resolve_right done
  have l := (monotone ev b).1
  have due : (run ev p).offered < (run ev p).latest := by omega
  have hint := (safe ev p).2.2 a due
  refine ⟨p+1, Nat.le.step b, ?_⟩
  rw [run, ep]
  simp [step, a, hint, due, l]

/-- A fair scheduler is a real assumption. A persistent hint alone is insufficient. -/
def stalled : Schedule
  | 0 => .arrive
  | _ + 1 => .wait

theorem no_service (n : Nat) :
    (run stalled (n + 1)).hint = true ∧
      (run stalled (n + 1)).offered < (run stalled (n + 1)).latest := by
  induction n with
  | zero => exact ⟨rfl, Nat.lt_succ_self 0⟩
  | succ _ ih => exact ih

/-- An in-flight arrival without the final recheck gives a fixed point for
both fair service opportunities. Neither polling nor finishing rescues it. -/
theorem lost_without_recheck :
    let busy := step (step initial .arrive) .poll
    let lost := release (step busy .arrive) false
    lost.offered < lost.latest ∧ lost.active = false ∧ lost.hint = false ∧
      step lost .poll = lost ∧ step lost .finish = lost := by
  decide

end H27.Wake
