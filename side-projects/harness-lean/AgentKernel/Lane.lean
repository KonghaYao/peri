import AgentKernel.Queue

/-! Identity-level safety for one eligible serial FIFO. Only successful
history handoffs advance the head. The ledger is a mathematical projection,
not an extra in-memory copy. No cancellation, suppression or history deletion. -/
namespace AgentKernel.Lane

structure State where
  pending : List Nat
  landed : List Nat
  deriving DecidableEq, Repr

def State.ledger (s : State) := s.landed ++ s.pending

def Safe (cap : Nat) (s : State) := s.pending.length ≤ cap ∧ s.ledger.Nodup

inductive Event where
  | submit (id : Nat)
  | handoff (count : Nat)
  | rollback
  deriving DecidableEq, Repr

def accepted (cap : Nat) (s : State) : Event → List Nat
  | .submit d => if Queue.offer cap s.pending s.landed d = .accept then [d] else []
  | _ => []

def step (cap : Nat) (s : State) : Event → State
  | .submit d => {s with pending := s.pending ++ accepted cap s (.submit d)}
  | .handoff n => ⟨Queue.wait s.pending [] n, s.landed ++ Queue.serve s.pending [] n⟩
  | .rollback => s

theorem unchanged {cap d : Nat} {s : State}
    (h : Queue.offer cap s.pending s.landed d ≠ .accept) :
    step cap s (.submit d) = s := by simp [step, accepted, h]

theorem ledger_step (cap : Nat) (s : State) (e : Event) :
    (step cap s e).ledger = s.ledger ++ accepted cap s e := by
  cases e <;> simp [State.ledger, step, accepted, List.append_assoc, Queue.rejoin]

theorem preserves {cap : Nat} {s : State} (h : Safe cap s) (e : Event) :
    Safe cap (step cap s e) := by
  obtain ⟨hc, hu⟩ := h
  unfold Safe
  rw [ledger_step]
  cases e with
  | submit d =>
    by_cases ha : Queue.offer cap s.pending s.landed d = .accept
    · obtain ⟨hp, hl, hk⟩ := (Queue.accept_iff ..).mp ha
      simp only [step, accepted, if_pos ha, List.length_append, List.length_singleton]
      refine ⟨hk, List.pairwise_append.mpr ⟨hu, by simp, ?_⟩⟩
      intro a ha' b hb
      simp only [List.mem_singleton] at hb
      subst b
      intro he
      subst a
      simp [State.ledger, hp, hl] at ha'
    · simp [unchanged ha, accepted, ha, hc, hu]
  | handoff n =>
    simp only [step, Queue.wait_length, Queue.next, List.length_nil, accepted,
      List.append_nil, and_iff_left hu]
    omega
  | rollback => exact ⟨hc, by simpa [accepted] using hu⟩

def run (cap : Nat) (s : State) (es : List Event) := es.foldl (step cap) s

def admitted (cap : Nat) : State → List Event → List Nat
  | _, [] => []
  | s, e :: es => accepted cap s e ++ admitted cap (step cap s e) es

/-- Every finite observation, including a prefix of a never-ending run. -/
theorem all_prefixes {cap : Nat} {s : State} (h : Safe cap s) (es : List Event) :
    Safe cap (run cap s es) ∧
    (run cap s es).ledger = s.ledger ++ admitted cap s es := by
  induction es generalizing s with
  | nil => simp [run, admitted, h]
  | cons e es ih =>
    obtain ⟨hs, he⟩ := ih (preserves h e)
    refine ⟨hs, ?_⟩
    change (run cap (step cap s e) es).ledger = _
    rw [he, ledger_step, List.append_assoc, admitted]

theorem from_empty (cap : Nat) (es : List Event) :
    let s := run cap ⟨[], []⟩ es
    s.pending.length ≤ cap ∧ s.ledger.Nodup ∧
      s.landed ++ s.pending = admitted cap ⟨[], []⟩ es := by
  obtain ⟨⟨hc, hu⟩, he⟩ :=
    all_prefixes (cap := cap) (s := ⟨[], []⟩) (by simp [Safe, State.ledger]) es
  exact ⟨hc, hu, by simpa [State.ledger] using he⟩

/-- A single ordered stream of offers, rollbacks and successful handoffs.
Using separate slots preserves order even when a poll precedes an offer. -/
abbrev Stream := Nat → Event

def trace (cap : Nat) (s : State) (e : Stream) : Nat → State
  | 0 => s
  | n+1 => step cap (trace cap s e n) (e n)

def arrivals (cap : Nat) (s : State) (e : Stream) (n : Nat) :=
  accepted cap (trace cap s e n) (e n)

def service (e : Stream) (n : Nat) :=
  match e n with
  | .handoff k => k
  | _ => 0

theorem stream_safe {cap : Nat} {s : State} (h : Safe cap s) (e : Stream) (n : Nat) :
    Safe cap (trace cap s e n) := by
  induction n with
  | zero => exact h
  | succ n ih => exact preserves ih _

/-- The two views use the same accepted inputs and service at every time. -/
theorem projects (cap : Nat) (s : State) (e : Stream) (n : Nat) :
    let a := arrivals cap s e
    (trace cap s e n).pending = Queue.pending s.pending a (service e) n ∧
    (trace cap s e n).landed = s.landed ++ Queue.out s.pending a (service e) n := by
  induction n with
  | zero => simp [trace, Queue.pending, Queue.out]
  | succ n ih =>
    dsimp only at ih ⊢
    rw [trace, Queue.pending, Queue.out, ← ih.1, ← List.append_assoc, ← ih.2]
    unfold service arrivals
    cases e n <;> simp [step, accepted, Queue.wait, Queue.serve]

end AgentKernel.Lane
