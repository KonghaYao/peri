import Init

/-! One invocation of run_react_loop. The counter is per run. The two
Receive states distinguish a fresh iteration from a prepaid steer retry. -/
namespace AgentKernel.Control

inductive Phase where
  | receive | steer | compact | reason | act | stopped
  deriving DecidableEq, Repr

structure State where
  pc : Phase
  used : Nat
  acts : Nat
  deriving DecidableEq, Repr

def start : State := ⟨.receive, 0, 0⟩

inductive Event where
  | retry | idle | hookStop | limit | abort
  | admit | defer | prepared | answered | acted
  deriving DecidableEq, Repr

/-- External observations distinguish an idle, a retry and a need to proceed.
Compact denotes admission to its preparation, including the steer check. -/
def step (budget : Nat) (s : State) (e : Event) : Option State :=
  match s.pc, e with
  | .stopped, _ => none
  | _, .abort => some { s with pc := .stopped }
  | .receive, .retry | .steer, .retry => some s
  | .receive, .idle | .steer, .idle | .receive, .hookStop | .steer, .hookStop =>
    some { s with pc := .stopped }
  | .receive, .limit => if budget ≤ s.used then some { s with pc := .stopped } else none
  | .receive, .admit =>
    if s.used < budget then some ⟨.compact, s.used + 1, s.acts⟩ else none
  | .steer, .admit => some { s with pc := .compact }
  | .compact, .defer | .reason, .defer => some { s with pc := .steer }
  | .compact, .prepared => some { s with pc := .reason }
  | .reason, .answered => some { s with pc := .act }
  | .act, .acted => some ⟨.receive, s.used, s.acts + 1⟩
  | _, _ => none

def credit : Phase → Nat
  | .steer | .compact | .reason | .act => 1
  | _ => 0

def Inv (budget : Nat) (s : State) : Prop :=
  s.used ≤ budget ∧ s.acts + credit s.pc ≤ s.used ∧
    (s.pc ≠ .stopped → s.acts + credit s.pc = s.used)

theorem initial (b : Nat) : Inv b start := by simp [Inv, start, credit]

theorem preserve {b : Nat} {s t : State} {e : Event} (h : Inv b s)
    (ok : step b s e = some t) : Inv b t := by
  rcases s with ⟨pc, used, acts⟩
  cases pc <;> cases e <;> simp [step] at ok <;>
    (try obtain ⟨_, rfl⟩ := ok) <;> (try subst t) <;> simp_all [Inv, credit] <;> omega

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

/-- A loop may run forever. Safety at any observation needs only its prefix. -/
theorem running_safe {b : Nat} {states : Nat → State} {events : Nat → Event}
    (first : states 0 = start) (legal : ∀ i, step b (states i) (events i) = some (states (i+1)))
    (n : Nat) : Inv b (states n) := by
  induction n with
  | zero => rw [first]; exact initial b
  | succ n ih => exact preserve ih (legal n)

end AgentKernel.Control
