import H07.Durable.Routing

/-! H07.5.6. One successful fork, after the identities and the task are durable.
A cold completion and a warm completion need not send the same result body.
A parent request exposing a notification is distinct from committing an answer. -/
namespace H07.Durable.Family

open Routing

structure Job where
  parent : String
  child : String
  result : String
  plan : Plan
  visit : Visit
  coldBody : Option String
  respond : Option String → String

/-- Logical IDs after matching the two runs by fork. Only the child result
field of the notice is retained, not reminder wording or transport IDs. -/
structure Notice where
  sender : String
  recipient : String
  body : Option String
  deriving DecidableEq

structure Disk where
  childResult : Option String
  mq : Option Notice
  history : List Notice
  parentAnswer : Option String
  deriving DecidableEq

structure State where
  disk : Disk
  /-- Ghost bit. Did a process die before the child terminal transaction? -/
  cold : Bool
  awaiting : Bool
  /-- Requests with the parent's result notice, including lost attempts. -/
  requests : Nat
  deriving DecidableEq

inductive Action where
  | crash | commit | take | request | answer

def start (b : Bool) : State := ⟨⟨none, none, [], none⟩, b, false, 0⟩

def notice (j : Job) (b : Bool) : Notice :=
  ⟨j.child, j.parent, if b then j.coldBody else some j.result⟩

/-- One crash leaves the committed terminal record, queue and history intact.
Commit denotes successful insertion, excluding an ambiguous store reply.
The cold route is obtained from the actual preparation model. -/
def step (j : Job) (s : State) : Action → State
  | .crash =>
    { s with awaiting := false, cold := if s.disk.childResult.isNone then true else s.cold }
  | .commit =>
    if s.disk.childResult.isSome then s else
    let route := if s.cold then settle j.plan j.child j.visit (.submit .inserted)
                 else some (j.parent, Reply.inserted)
    match route with
    | some (target, .inserted) =>
      let row := { notice j s.cold with recipient := target }
      { s with disk := { s.disk with childResult := some j.result, mq := some row } }
    | _ => s
  | .take =>
    match s.disk.mq with
    | none => s
    | some row =>
      { s with disk := { s.disk with mq := none, history := s.disk.history ++ [row] } }
  | .request =>
    if !s.awaiting && s.disk.parentAnswer.isNone && !s.disk.history.isEmpty then
      { s with awaiting := true, requests := s.requests + 1 }
    else s
  | .answer =>
    match s.awaiting, s.disk.history.head? with
    | true, some row =>
      let d := { s.disk with parentAnswer := some (j.respond row.body) }
      { s with disk := d, awaiting := false }
    | _, _ => s

def run (j : Job) (s : State) (xs : List Action) := xs.foldl (step j) s

def queued (j : Job) (b : Bool) : State :=
  ⟨⟨some j.result, some (notice j b), [], none⟩, b, false, 0⟩

def handed (j : Job) (b : Bool) (n : Nat) (pending : Bool) : State :=
  ⟨⟨some j.result, none, [notice j b], none⟩, b, pending, n⟩

def closed (j : Job) (b : Bool) : Disk :=
  ⟨some j.result, none, [notice j b], some (j.respond (notice j b).body)⟩

inductive Shape (j : Job) : State → Prop where
  | active (b) : Shape j (start b)
  | inQueue (b) : Shape j (queued j b)
  | recorded (b n) : Shape j (handed j b n false)
  | sent (b n) : Shape j (handed j b (n + 1) true)
  | answered (b n) : Shape j ⟨closed j b, b, false, n + 1⟩

theorem commit_route {j : Job} (ok : Eligible j.plan j.child j.visit j.parent) (b : Bool) :
    step j (start b) .commit = queued j b := by
  have route : settle j.plan j.child j.visit (.submit .inserted) = some (j.parent, .inserted) :=
    settle_iff.mpr ⟨ok, rfl⟩
  cases b <;> simp [step, start, route, notice, queued]

theorem preserve {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    {s} (h : Shape j s) (a : Action) : Shape j (step j s a) := by
  cases h with
  | active b =>
    cases a
    · exact Shape.active true
    · rw [commit_route ok]
      exact Shape.inQueue b
    all_goals exact Shape.active b
  | inQueue b =>
    cases a <;> first | exact Shape.inQueue b | exact Shape.recorded b 0
  | recorded b n =>
    cases a <;> first | exact Shape.recorded b n | exact Shape.sent b n
  | sent b n =>
    cases a <;> first
      | exact Shape.sent b n
      | exact Shape.recorded b (n + 1)
      | exact Shape.answered b n
  | answered b n =>
    cases a <;> exact Shape.answered b n

theorem prefix_shape {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    (xs : List Action) : Shape j (run j (start false) xs) := by
  suffices ∀ s, Shape j s → Shape j (run j s xs) from this _ (Shape.active false)
  induction xs with
  | nil => exact fun _ h => h
  | cons a xs ih => exact fun _ h => ih _ (preserve ok h a)

theorem completion {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    (xs : List Action) (done : (run j (start false) xs).disk.parentAnswer ≠ none) :
    let s := run j (start false) xs
    s.disk = closed j s.cold ∧ 0 < s.requests := by
  have h := prefix_shape ok xs
  generalize run j (start false) xs = s at *
  cases h <;> simp_all [start, queued, handed, closed]

def control : List Action := [.commit, .take, .request, .answer]

theorem baseline (j : Job) : run j (start false) control = ⟨closed j false, false, false, 1⟩ :=
  rfl

/-- Ignore notice content, parent answer text, and transient attempts.
Retain the child's own result, outstanding queue, handoff multiplicity
and endpoints, and the fact of a committed parent answer. -/
def structureView (d : Disk) :=
  (d.childResult, d.mq, d.history.map (fun r => (r.sender, r.recipient)), d.parentAnswer.isSome)

theorem structural {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    (xs : List Action) (done : (run j (start false) xs).disk.parentAnswer ≠ none) :
    structureView (run j (start false) xs).disk = structureView (run j (start false) control).disk := by
  rw [(completion ok xs done).1, baseline]
  rfl

theorem same_iff {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    (xs : List Action) (done : (run j (start false) xs).disk.parentAnswer ≠ none) :
    (run j (start false) xs).disk = (run j (start false) control).disk ↔
      (run j (start false) xs).cold = false ∨ j.coldBody = some j.result := by
  rw [(completion ok xs done).1, baseline]
  cases (run j (start false) xs).cold
  · simp
  · simp [closed, notice]
    exact fun h => congrArg j.respond h

/-- The normal publication was already committed. A later restart does
not rebuild the payload, even if it interrupts a request before its answer. -/
theorem after_commit {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    (xs : List Action) (done : (run j (start false) (.commit :: xs)).disk.parentAnswer ≠ none) :
    (run j (start false) (.commit :: xs)).disk = (run j (start false) control).disk := by
  apply (same_iff ok _ done).mpr
  left
  suffices ∀ s, s.disk.childResult ≠ none → s.cold = false → (run j s xs).cold = false by
    exact this (queued j false) (by simp [queued]) rfl
  clear done
  induction xs with
  | nil => exact fun _ _ h => h
  | cons a xs ih =>
    intro s stored warm
    apply ih (step j s a)
    all_goals
      cases a <;> simp [step, stored, warm] <;> split <;> simp_all

def Equivalent (j : Job) : Prop :=
  ∀ xs, (run j (start false) xs).disk.parentAnswer ≠ none →
    (run j (start false) xs).disk = (run j (start false) control).disk

theorem recovery {j : Job} (ok : Eligible j.plan j.child j.visit j.parent) :
    run j (start false) (.crash :: control) = ⟨closed j true, true, false, 1⟩ := by
  change run j (step j (start true) .commit) [.take, .request, .answer] = _
  rw [commit_route ok]
  rfl

theorem equivalent_iff {j : Job} (ok : Eligible j.plan j.child j.visit j.parent) :
    Equivalent j ↔ j.coldBody = some j.result := by
  constructor
  · intro h
    have done : (run j (start false) (.crash :: control)).disk.parentAnswer ≠ none := by
      rw [recovery ok]
      simp [closed]
    have condition := (same_iff ok _ done).mp (h _ done)
    simpa [recovery ok] using condition
  · exact fun h xs done => (same_iff ok xs done).mpr (Or.inr h)

def fixture : Job :=
  ⟨"P", "C", "child-code-73491",
    ⟨"P", ["P", "C"], ["P", "C"], fun _ => false, fun _ => some "P"⟩,
    cold "P", none,
    fun body => if body = some "child-code-73491" then "parent-read-73491"
                else "parent-result-unavailable"⟩

theorem prepared : Eligible fixture.plan fixture.child fixture.visit fixture.parent :=
  choose_iff.mp (by decide)

theorem not_equivalent : ¬ Equivalent fixture := by
  rw [equivalent_iff prepared]
  decide

theorem answer_differs :
    (run fixture (start false) control).disk.parentAnswer = some "parent-read-73491" ∧
    (run fixture (start false) (.crash :: control)).disk.parentAnswer =
      some "parent-result-unavailable" := by decide

theorem queued_before_take :
    let s := run fixture (start false) [.commit, .crash]
    s.disk.mq = some (notice fixture false) ∧ s.disk.history = [] ∧
    s.requests = 0 ∧ s.disk.parentAnswer = none := by decide

theorem request_repeated :
    let s := run fixture (start false) [.commit, .take, .request, .crash, .request, .answer]
    s.disk = (run fixture (start false) control).disk ∧ s.requests = 2 ∧
    s.disk.history.length = 1 := by decide

theorem three_crashes :
    let s := run fixture (start false)
      [.crash, .commit, .crash, .take, .request, .crash, .request, .answer]
    s.disk = closed fixture true ∧ s.requests = 2 ∧
    s.disk.parentAnswer = some "parent-result-unavailable" := by decide

/-- Counterfactual payload preservation, without any change to routing. -/
theorem with_result :
    Equivalent { fixture with coldBody := some fixture.result } := by
  apply (equivalent_iff (j := { fixture with coldBody := some fixture.result }) prepared).mpr
  rfl

end H07.Durable.Family
