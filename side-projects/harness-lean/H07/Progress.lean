import H07.Control

/-! Bounded work does not exclude infinitely many free retries. We bound
every prefix, and rule out infinite runs under a bound on their retry costs. -/
namespace H07.Control

def run (b : Nat) (s : State) : List Event → Option State
  | [] => some s
  | e :: es => (step b s e).bind fun t => run b t es

theorem invariant {b : Nat} {s t : State} {es : List Event}
    (inv : Inv b s) (ok : run b s es = some t) : Inv b t := by
  induction es generalizing s with
  | nil =>
    simp [run] at ok
    exact ok ▸ inv
  | cons e es ih =>
    simp only [run, Option.bind_eq_some] at ok
    obtain ⟨mid, h, rest⟩ := ok
    exact ih (preserve inv h) rest

theorem acts_bounded {b : Nat} {t : State} {es : List Event}
    (ok : run b start es = some t) : t.acts ≤ t.used ∧ t.used ≤ b := by
  obtain ⟨le, paid, _⟩ := invariant (initial b) ok
  omega

def tailCost : Phase → Nat
  | .receive => 1
  | .steer => 5
  | .compact => 4
  | .reason => 3
  | .act => 2
  | .stopped => 0

def potential (b : Nat) (s : State) : Nat := 4 * (b - s.used) + tailCost s.pc

def charge : Event → Nat
  | .retry => 1
  | .defer => 3
  | _ => 0

theorem descent {b : Nat} {s t : State} {e : Event}
    (ok : step b s e = some t) :
    potential b t + 1 ≤ potential b s + charge e := by
  rcases s with ⟨pc, used, acts⟩
  cases pc <;> cases e <;> simp [step] at ok <;>
    (try obtain ⟨_, rfl⟩ := ok) <;> (try subst t) <;>
    simp [potential, tailCost, charge] <;> omega

theorem prefix_bound {b : Nat} {s t : State} {es : List Event}
    (ok : run b s es = some t) :
    es.length + potential b t ≤ potential b s + (es.map charge).sum := by
  induction es generalizing s with
  | nil =>
    simp [run] at ok
    simp [ok]
  | cons e es ih =>
    simp only [run, Option.bind_eq_some] at ok
    obtain ⟨mid, h, rest⟩ := ok
    have one := descent h
    have more := ih rest
    simp only [List.length_cons, List.map_cons, List.sum_cons]
    omega

def Infinite (b : Nat) (states : Nat → State) (events : Nat → Event) : Prop :=
  states 0 = start ∧ ∀ i, step b (states i) (events i) = some (states (i+1))

def spent (events : Nat → Event) : Nat → Nat
  | 0 => 0
  | i+1 => spent events i + charge (events i)

/-- Any infinite execution would need unbounded retry/defer overhead. -/
theorem terminates {b : Nat} {states : Nat → State} {events : Nat → Event}
    (bound : Nat) (limited : ∀ n, spent events n ≤ bound) :
    ¬ Infinite b states events := by
  rintro ⟨first, legal⟩
  have inequality (n : Nat) :
      n + potential b (states n) ≤ 4*b + 1 + spent events n := by
    induction n with
    | zero => simp [first, start, potential, tailCost, spent]
    | succ n ih =>
      have h := descent (legal n)
      rw [spent]
      omega
  have h := inequality (4*b+1+bound+1)
  have h' := limited (4*b+1+bound+1)
  omega

theorem budget_alone_insufficient (b : Nat) :
    ¬ ∀ states events, ¬ Infinite b states events := by
  intro bad
  exact bad (fun _ => start) (fun _ => .retry) ⟨rfl, fun _ => rfl⟩

theorem no_successor_after_stop (b : Nat) (s : State) (h : s.pc = .stopped)
    (e : Event) : step b s e = none := by simp [step, h]

/-- Every nonterminal control state has a non-error successor. This does not
force an external waiter to return or a scheduler to take the step. -/
theorem progress {b : Nat} {s : State} (live : s.pc ≠ .stopped) :
    ∃ e t, e ≠ Event.abort ∧ step b s e = some t := by
  rcases s with ⟨ph, used, acts⟩
  cases ph with
  | receive | steer => exact ⟨.retry, _, by decide, rfl⟩
  | compact => exact ⟨.prepared, _, by decide, rfl⟩
  | reason => exact ⟨.answered, _, by decide, rfl⟩
  | act => exact ⟨.acted, _, by decide, rfl⟩
  | stopped => exact False.elim (live rfl)

theorem maximal_stopped {b : Nat} {s : State}
    (last : ∀ e, step b s e = none) : s.pc = .stopped := by
  apply Classical.byContradiction
  intro h
  obtain ⟨e, t, _, ok⟩ := progress (b := b) h
  rw [last] at ok
  contradiction

theorem zero_budget :
    run 0 start [.idle] = some ⟨.stopped, 0, 0⟩ ∧
    run 0 start [.hookStop] = some ⟨.stopped, 0, 0⟩ ∧
    run 0 start [.limit] = some ⟨.stopped, 0, 0⟩ ∧
    run 0 start [.admit] = none := by decide

theorem final_at_limit :
    run 1 start [.admit, .prepared, .answered, .acted, .idle] =
      some ⟨.stopped, 1, 1⟩ := by decide

/-- Three preparations, two charges. The first Act can set the tools flag. This witness also attains the length bound. -/
theorem deferred_at_limit :
    run 2 start [.admit, .prepared, .answered, .acted, .admit, .prepared, .defer,
                 .admit, .prepared, .answered, .acted, .idle] =
      some ⟨.stopped, 2, 2⟩ := by decide

end H07.Control
