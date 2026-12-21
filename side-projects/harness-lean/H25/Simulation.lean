import H07.Progress

/-! H25. The concrete side below is a control-flow model, not a Rust semantics.
An observation map is fixed before quantifying over concrete runs. -/
namespace H25.Simulation

variable {C A I O : Type}

/-- A finite path, including its ordered labels and both endpoints. -/
inductive Path {X L : Type} (step : X → L → X → Prop) : X → List L → X → Prop where
  | nil (x) : Path step x [] x
  | cons {x y z i tail} : step x i y → Path step y tail z → Path step x (i :: tail) z

theorem Path.join {step : A → O → A → Prop} {x y z : A} {left right : List O}
    (l : Path step x left y) (r : Path step y right z) : Path step x (left ++ right) z := by
  induction l with
  | nil => exact r
  | cons h _ ih => exact .cons h (ih r)

/-- One concrete edge can represent zero, one or several abstract steps. -/
def Simulates (impl : C → I → C → Prop) (spec : A → O → A → Prop)
    (observe : I → List O) (rel : C → A → Prop) : Prop :=
  ∀ {c i d a}, rel c a → impl c i d →
    ∃ b, Path spec a (observe i) b ∧ rel d b

theorem lift_path {impl : C → I → C → Prop} {spec : A → O → A → Prop}
    {observe : I → List O} {rel : C → A → Prop}
    (sim : Simulates impl spec observe rel) {c d a xs}
    (start : rel c a) (run : Path impl c xs d) :
    ∃ b, Path spec a (xs.flatMap observe) b ∧ rel d b := by
  induction run generalizing a with
  | nil => exact ⟨_, .nil _, start⟩
  | cons edge _ ih =>
    obtain ⟨_, before, link⟩ := sim start edge
    obtain ⟨_, after, finish⟩ := ih link
    exact ⟨_, before.join after, finish⟩

/-- An abstract invariant on every reachable state suffices when it reflects
to the desired concrete property. There is no progress assumption here. -/
theorem transfer {impl : C → I → C → Prop} {spec : A → O → A → Prop}
    {observe : I → List O} {rel : C → A → Prop}
    {p : A → Prop} {q : C → Prop} {c a}
    (sim : Simulates impl spec observe rel) (start : rel c a)
    (safe : ∀ {os b}, Path spec a os b → p b)
    (reflect : ∀ {d b}, rel d b → p b → q d)
    {xs d} (run : Path impl c xs d) : q d := by
  obtain ⟨_, path, link⟩ := lift_path (impl := impl) (spec := spec) (observe := observe) (rel := rel) sim start run
  exact reflect link (safe path)

open H07.Control

def Infinite {X L : Type} (edge : X → L → X → Prop) (initialState : X) : Prop :=
  ∃ state : Nat → X, state 0 = initialState ∧ ∀ n, ∃ label, edge (state n) label (state (n + 1))

/-- A halted abstract system and one concrete state with a silent self-loop. -/
theorem refute_progress_transfer :
    ¬ ∀ (impl spec : Unit → Unit → Unit → Prop) (obs : Unit → List Unit)
        (rel : Unit → Unit → Prop), Simulates impl spec obs rel → rel () () →
        ¬ Infinite spec () → ¬ Infinite impl () := by
  intro claim
  let spin := fun (_ _ _ : Unit) => True
  let halt := fun (_ _ _ : Unit) => False
  let silent := fun (_ : Unit) => ([] : List Unit)
  have model : Simulates spin halt silent Eq := by
    intro x label y a _ _
    exact ⟨a, .nil _, Subsingleton.elim _ _⟩
  have stops : ¬ Infinite halt () := by
    rintro ⟨_, _, more⟩
    exact (more 0).elim (fun _ h => h)
  exact claim spin halt silent Eq (@model) rfl stops ⟨fun _ => (), rfl, fun _ => ⟨(), trivial⟩⟩

/-- Local program points. The quiet branch separates a provisional result from
the last queue, registry and handoff checks. -/
inductive Loc where
  | poll | quiet | beforeCompact | beforeRequest | applying | returned
  deriving DecidableEq, Repr

/-- `finished` is a ghost counter of successful Act exits.
The other three data fields mirror the local variables of run_react_loop. -/
structure Frame where
  loc : Loc
  iterations : Nat
  finished : Nat
  steer : List Nat
  tools : Bool
  deriving DecidableEq, Repr

def fresh : Frame := ⟨.poll, 0, 0, [], false⟩

structure Sample where
  stop : Bool := false
  due : Bool := false
  wake : Nat := 0
  deferred : Nat := 0
  ready : Bool := false

inductive Gate where
  | hook | deadline | probe | exceeded | charge | reuse
  deriving DecidableEq, Repr

/-- Ordered tests after a successful Receive. `deferred` counts queue rows,
whereas `steer` names steering rows from an already paid iteration. -/
def choose (budget : Nat) (f : Frame) (r : Sample) : Gate :=
  if r.stop then .hook
  else if r.due then .deadline
  else if r.wake == 0 && r.deferred == 0 && !f.tools && !r.ready then .probe
  else if f.steer.isEmpty && f.iterations >= budget then .exceeded
  else if f.steer.isEmpty then .charge
  else .reuse

def enter (f : Frame) : Gate → Frame
  | .hook | .deadline | .exceeded => {f with loc := .returned}
  | .probe => {f with loc := .quiet}
  | .charge => {f with loc := .beforeCompact, iterations := f.iterations + 1}
  | .reuse => {f with loc := .beforeCompact}

/-- These are successive observations, not an atomic snapshot. -/
structure Recheck where
  queueChanged : Bool := false
  registryChanged : Bool := false
  waitWoke : Bool := false
  boardChanged : Bool := false
  lastQueueHasRequired : Bool := false

def raced (r : Recheck) : Bool :=
  r.queueChanged || r.registryChanged || r.waitWoke || r.boardChanged || r.lastQueueHasRequired

theorem last_enqueue_wins (r : Recheck) (late : r.lastQueueHasRequired = true) :
    raced r = true := by simp [raced, late]

inductive Label where
  | receive (gate : Gate)
  | changed | complete | pending | compact | late | answer | acted | failed
  deriving DecidableEq, Repr

/-- Source-shaped relation. It does not mention the abstract transition. -/
inductive Branch (b : Nat) : Frame → Label → Frame → Prop where
  | receive (f : Frame) (r : Sample) (pc : f.loc = .poll) :
      Branch b f (.receive (choose b f r)) (enter f (choose b f r))
  | retry (f : Frame) (pc : f.loc = .quiet) (r : Recheck) (yes : raced r = true) :
      Branch b f .changed {f with loc := .poll}
  | complete (f : Frame) (pc : f.loc = .quiet) (r : Recheck) (no : raced r = false) :
      Branch b f .complete {f with loc := .returned}
  | pending (f : Frame) (pc : f.loc = .beforeCompact) (tools : f.tools = true) (i : Nat) (is : List Nat) :
      Branch b f .pending {f with loc := .poll, steer := i :: is}
  | compact (f : Frame) (pc : f.loc = .beforeCompact) :
      Branch b f .compact {f with loc := .beforeRequest}
  | late (f : Frame) (pc : f.loc = .beforeRequest) (tools : f.tools = true) (i : Nat) (is : List Nat) :
      Branch b f .late {f with loc := .poll, steer := i :: is}
  | answer (f : Frame) (pc : f.loc = .beforeRequest) :
      Branch b f .answer {f with loc := .applying, steer := []}
  | acted (f : Frame) (pc : f.loc = .applying) (nextTools : Bool) :
      Branch b f .acted ⟨.poll, f.iterations, f.finished + 1, [], nextTools⟩
  | failed (f : Frame) (running : f.loc ≠ .returned) : Branch b f .failed {f with loc := .returned}

def project (f : Frame) : State :=
  let pc := match f.loc with
    | .poll | .quiet => if f.steer.isEmpty then Phase.receive else .steer
    | .beforeCompact => .compact
    | .beforeRequest => .reason
    | .applying => .act
    | .returned => .stopped
  ⟨pc, f.iterations, f.finished⟩

def observe : Label → List Event
  | .receive .hook => [.hookStop]
  | .receive .deadline | .failed => [.abort]
  | .receive .probe => []
  | .receive .exceeded => [.limit]
  | .receive .charge | .receive .reuse => [.admit]
  | .changed => [.retry]
  | .complete => [.idle]
  | .pending | .late => [.defer]
  | .compact => [.prepared]
  | .answer => [.answered]
  | .acted => [.acted]

def Spec (b : Nat) (s : State) (e : Event) (t : State) : Prop := step b s e = some t

def Related (f : Frame) (s : State) : Prop := project f = s

theorem starts : Related fresh start := rfl

theorem single {b s t e} (valid : step b s e = some t) : Path (Spec b) s [e] t :=
  .cons valid (.nil t)

theorem gate_path (b : Nat) (f : Frame) (r : Sample) (pc : f.loc = .poll) :
    Path (Spec b) (project f) (observe (.receive (choose b f r)))
      (project (enter f (choose b f r))) := by
  unfold choose
  split
  · apply single
    cases h : f.steer <;> simp [observe, enter, project, step, pc, h]
  split
  · apply single
    cases h : f.steer <;> simp [observe, enter, project, step, pc, h]
  split
  · simp [enter, observe, project, pc]
    exact .nil _
  cases h : f.steer with
  | nil =>
    by_cases le : b ≤ f.iterations
    · simp [h, le]
      apply single
      simp [project, enter, step, pc, h, le]
    · simp [h, le]
      apply single
      simp [project, enter, step, pc, h, Nat.lt_of_not_le le]
  | cons =>
    simp [h]
    apply single
    simp [project, enter, step, pc, h]

theorem refines (b : Nat) : Simulates (Branch b) (Spec b) observe Related := by
  intro f label g s related edge
  refine ⟨project g, ?_, rfl⟩
  rw [← show project f = s from related]
  cases edge with
  | receive r pc => exact gate_path b _ r pc
  | retry pc | complete pc =>
    apply single
    cases h : f.steer <;> simp [enter, project, pc, h, step]
  | failed running =>
    apply single
    cases h : f.loc <;> cases ids : f.steer <;> simp_all [project, step]
  | pending pc | compact pc | answer pc | late pc | acted pc =>
    apply single
    simp [project, pc, step]

theorem abstract_safe {b s t es} (h : Inv b s) (p : Path (Spec b) s es t) : Inv b t := by
  induction p with
  | nil => exact h
  | cons edge _ ih => exact ih (preserve h edge)

/-- A nontrivial instance of safety transfer to the branch model. -/
theorem branch_budget {b es f} (run : Path (Branch b) fresh es f) :
    f.finished ≤ f.iterations ∧ f.iterations ≤ b := by
  apply transfer (impl := Branch b) (spec := Spec b) (observe := observe) (rel := Related)
    (p := Inv b) (q := fun g => g.finished ≤ g.iterations ∧ g.iterations ≤ b)
    (refines b) starts (fun path => abstract_safe (initial b) path) _ run
  intro g t relation h
  rw [← show project g = t from relation] at h
  exact ⟨Nat.le_trans (Nat.le_add_right _ _) h.2.1, h.1⟩

/-- Hook stop wins even at the deadline with work waiting and no budget. -/
theorem stop_first (b : Nat) (f : Frame) (r : Sample) (stop : r.stop = true) :
    choose b f r = .hook := by simp [choose, stop]

theorem zero_work_exceeds :
    Branch 0 fresh (.receive .exceeded) ⟨.returned, 0, 0, [], false⟩ :=
  .receive fresh { wake := 1 } rfl

theorem zero_quiet_finishes :
    Path (Branch 0) fresh [.receive .probe, .complete] ⟨.returned, 0, 0, [], false⟩ :=
  .cons (.receive fresh {} rfl) (.cons (.complete _ rfl {} rfl) (.nil _))

/-- Even a final answer at the budget boundary must pass the last poll.
The check can race and require another poll without consuming budget. -/
theorem last_check_races :
    Path (Branch 1) fresh
      [.receive .charge, .compact, .answer, .acted, .receive .probe, .changed, .receive .probe, .complete]
      ⟨.returned, 1, 1, [], false⟩ :=
  .cons (.receive fresh { wake := 1 } rfl)
    (.cons (.compact _ rfl)
      (.cons (.answer _ rfl)
        (.cons (.acted _ rfl false)
          (.cons (.receive _ {} rfl)
            (.cons (.retry _ rfl { registryChanged := true } rfl)
              (.cons (.receive _ {} rfl)
                (.cons (.complete _ rfl {} rfl) (.nil _))))))))

/-- A selected steer can re-enter Compact after the budget is fully charged. -/
theorem paid_retry :
    Path (Branch 2) fresh
      [.receive .charge, .compact, .answer, .acted, .receive .charge,
       .compact, .late, .receive .reuse]
      ⟨.beforeCompact, 2, 1, [7], true⟩ :=
  .cons (.receive fresh { wake := 1 } rfl)
    (.cons (.compact _ rfl)
      (.cons (.answer _ rfl)
        (.cons (.acted _ rfl true)
          (.cons (.receive _ {} rfl)
            (.cons (.compact _ rfl)
              (.cons (.late _ rfl rfl 7 [])
                (.cons (.receive _ {} rfl) (.nil _))))))))

-- A start-up defer before any Act is admitted by Control.
theorem startup_defer :
  H07.Control.run 1 H07.Control.start [.admit, .prepared, .defer] =
    some ⟨.steer, 1, 0⟩ := by decide

-- The more detailed model rules out that startup sequence.
theorem no_steer_before_tools {b : Nat} {f g : Frame} {es : List Label}
   (p : Path (Branch b) f es g) (first : f.tools = false) (noneYet : Label.acted ∉ es) :
   Label.late ∉ es ∧ Label.pending ∉ es ∧ g.tools = false := by
  induction p with
  | nil => simp [first]
  | @cons x y z l tail edge _ ih =>
    simp only [List.mem_cons, not_or] at noneYet
    have next : y.tools = false ∧ l ≠ .late ∧ l ≠ .pending := by
      cases edge with
      | receive r pc =>
        cases h : choose b x r <;> simp [enter, first]
      | _ => simp_all
    obtain ⟨tail1, tail2, last⟩ := ih next.1 noneYet.2
    simp [Ne.symm next.2.1, Ne.symm next.2.2, tail1, tail2, last]

theorem startup_defer_unreachable (f : Frame) :
   ¬ Path (Branch 1) fresh [.receive .charge, .compact, .late] f := by
  intro p
  have no := no_steer_before_tools p rfl (by decide)
  exact no.1 (by decide)

-- Realizable H25 after a previous tool-using Act: three preparations, two charges.
theorem after_tools :
  Path (Branch 2) fresh
    [.receive .charge, .compact, .answer, .acted, .receive .charge, .compact, .late,
      .receive .reuse, .compact, .answer, .acted, .receive .probe, .complete]
    ⟨.returned, 2, 2, [], false⟩ :=
  paid_retry.join (.cons (.compact _ rfl)
    (.cons (.answer _ rfl) (.cons (.acted _ rfl false)
      (.cons (.receive _ {} rfl) (.cons (.complete _ rfl {} rfl) (.nil _))))))

theorem refute_always_charge :
    ¬ ∀ (b : Nat) (es : List Label) (f : Frame), Path (Branch b) fresh es f →
      f.loc = .beforeCompact → f.iterations = (es.filter fun l =>
        decide (l = .receive .charge ∨ l = .receive .reuse)).length := by
  intro all
  have impossible := all 2 _ _ paid_retry rfl
  exact (by decide : (2 : Nat) ≠ 3) impossible

/-- Check the ghost counter and the actual debit count against labels. -/
theorem counts {b f g labels} (p : Path (Branch b) f labels g) :
    g.finished = f.finished + labels.count .acted ∧
    g.iterations = f.iterations + labels.count (.receive .charge) := by
  induction p with
  | nil => simp
  | @cons x y z l rest h _ ih =>
    obtain ⟨finish, used⟩ := ih
    rw [finish, used]
    cases h with
    | receive r pc =>
      cases e : choose b x r <;> simp [enter, List.count_cons] <;> omega
    | _ => simp [List.count_cons] <;> omega

theorem observed_budget {b es f} (run : Path (Branch b) fresh es f) :
    es.count .acted ≤ es.count (.receive .charge) ∧ es.count (.receive .charge) ≤ b := by
  obtain ⟨finish, used⟩ := counts run
  simp [fresh] at finish used
  rw [← finish, ← used]
  exact branch_budget run

/-- At most one silent probe may be outstanding. -/
def probing (f : Frame) : Nat := if f.loc = .quiet then 1 else 0

theorem branch_length {b x y l} (edge : Branch b x l y) :
    1 + probing x ≤ 2 * (observe l).length + probing y := by
  cases edge with
  | receive r pc =>
    cases h : choose b x r <;> simp [probing, pc, observe, enter]
  | _ => simp [probing, observe] <;> split <;> omega

theorem projected_length {b x y es} (p : Path (Branch b) x es y) :
    es.length + probing x ≤ 2 * (es.flatMap observe).length + probing y := by
  induction p with
  | nil => simp
  | cons edge _ ih =>
    have inequality := branch_length edge
    simp only [List.length_cons, List.flatMap_cons, List.length_append]
    omega

theorem abstract_run {b x y os} (p : Path (Spec b) x os y) :
    H07.Control.run b x os = some y := by
  induction p with
  | nil => rfl
  | cons edge _ ih =>
    unfold Spec at edge
    rw [H07.Control.run, edge]
    exact ih

/-- Cost is computed after observation, but length counts all branch steps. -/
theorem branch_bound {b es f} (p : Path (Branch b) fresh es f) :
    es.length ≤ 2 * (4 * b + 1 + ((es.flatMap observe).map charge).sum) + 1 := by
  obtain ⟨_, path, _⟩ := lift_path (impl := Branch b) (spec := Spec b) (observe := observe)
    (rel := Related) (refines b) starts p
  have work := prefix_bound (abstract_run path)
  have ratio := projected_length p
  have probe : probing f ≤ 1 := by unfold probing; split <;> decide
  simp only [potential, start, tailCost, Nat.sub_zero] at work
  omega

end H25.Simulation
