import H07.Durable.Family

/-! H07.5.6. One durable fork and fixed child result. Candidate notice
bodies may change at every settlement. A failed attempt is known not to
have committed. An ambiguous database reply is outside this model. -/
namespace H07.Durable.FamilyRetry

open Family Routing

inductive Event where
  | failed (body : Option String)
  | commit (body : Option String)
  | crash | take | request | answer

/-- Erase only attempts that had no durable or request-side effect. -/
def actions : List Event → List Action
  | [] => []
  | .failed _ :: xs => actions xs
  | .commit _ :: xs => .commit :: actions xs
  | .crash :: xs => .crash :: actions xs
  | .take :: xs => .take :: actions xs
  | .request :: xs => .request :: actions xs
  | .answer :: xs => .answer :: actions xs

/-- Outer none means no commit. Inner none is a committed notice without
a result, which must never be skipped in search of a better candidate. -/
def first : List Event → Option (Option String)
  | [] => none
  | .commit body :: _ => some body
  | _ :: xs => first xs

/-- Each settlement uses its own body. No lookahead or first-winner oracle. -/
def advance (j : Job) (s : State) : Event → State
  | .failed _ => s
  | .commit body => step { j with coldBody := body } s .commit
  | .crash => step j s .crash
  | .take => step j s .take
  | .request => step j s .request
  | .answer => step j s .answer

def execute (j : Job) (xs : List Event) := xs.foldl (advance j) (start false)

theorem stored {j : Job} (ok : Eligible j.plan j.child j.visit j.parent) (s : State) :
    (step j s .commit).disk.childResult.isSome = true := by
  have route : settle j.plan j.child j.visit (.submit .inserted) = some (j.parent, .inserted) :=
    settle_iff.mpr ⟨ok, rfl⟩
  cases h : s.disk.childResult <;> cases b : s.cold <;> simp [step, h, b, route]

theorem late_commit (j : Job) (s : State) (b : Option String)
    (saved : s.disk.childResult.isSome = true) : advance j s (.commit b) = s := by
  simp [advance, step, saved]

theorem commit_flag {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    (xs : List Event) (s : State) :
    (xs.foldl (advance j) s).disk.childResult.isSome =
      (s.disk.childResult.isSome || (first xs).isSome) := by
  induction xs generalizing s with
  | nil => simp [first]
  | cons e xs ih =>
    rw [List.foldl_cons, ih]
    cases e with
    | commit b =>
      rw [advance, stored (j := { j with coldBody := b }) ok]
      simp [first]
    | _ => simp [advance, step, first] <;> split <;> rfl

/-- The syntactic first commit agrees with actual durable insertion at
every prefix. Failed attempts, including ones with text, cannot set the flag. -/
theorem first_stored {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    (xs : List Event) :
    (execute j xs).disk.childResult.isSome = (first xs).isSome := by
  simpa [start, execute] using commit_flag ok xs (start false)

theorem reduce_trace {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    (xs : List Event) (s : State) (b : Option String)
    (h : s.disk.childResult.isSome = true ∨ (first xs).getD none = b) :
    xs.foldl (advance j) s = run { j with coldBody := b } s (actions xs) := by
  induction xs generalizing s with
  | nil => rfl
  | cons e xs ih =>
    rw [List.foldl_cons]
    have keep (saved : s.disk.childResult.isSome = true) :
        (advance j s e).disk.childResult.isSome = true := by
      simpa [saved] using commit_flag ok [e] s
    cases e with
    | commit body =>
      have winner : advance j s (.commit body) = step { j with coldBody := b } s .commit := by
        rcases h with saved | chosen
        · simp [advance, step, saved]
        · change body = b at chosen
          rw [chosen]
          rfl
      rw [winner]
      exact ih _ (.inl (stored (j := { j with coldBody := b }) ok s))
    | failed _ => exact ih s h
    | _ => exact ih _ (Or.imp_left keep h)

/-- Exact simulation, including queued prefixes, parent request counts
and crashes. No restrictions on earlier failed or later attempted bodies. -/
theorem collapse {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    (xs : List Event) :
    execute j xs = run { j with coldBody := (first xs).getD none } (start false) (actions xs) :=
  reduce_trace ok xs _ _ (.inr rfl)

/-- Even before a parent answers, the queue and history together hold
exactly the first successful notice, including a committed empty body. -/
theorem one_copy {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    (xs : List Event) :
    let s := execute j xs
    s.disk.mq.toList ++ s.disk.history =
      (first xs).toList.map (fun b => notice { j with coldBody := b } s.cold) := by
  have flag := first_stored ok xs
  have h := prefix_shape (j := { j with coldBody := (first xs).getD none }) ok (actions xs)
  rw [← collapse ok xs] at h
  generalize execute j xs = s at *
  cases h <;> cases f : first xs <;> simp_all [start, queued, handed, closed]

theorem same_iff {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    (xs : List Event) (done : (execute j xs).disk.parentAnswer ≠ none) :
    (execute j xs).disk = (run j (start false) control).disk ↔
      (execute j xs).cold = false ∨ first xs = some (some j.result) := by
  rw [collapse ok xs] at done ⊢
  refine (Family.same_iff (j := { j with coldBody := (first xs).getD none }) ok _ done).trans ?_
  apply or_congr Iff.rfl
  cases first xs <;> simp

/-- The first cold settlement alone distinguishes these runs. In both
traces a later commit carries the expected text, but cannot repair an
earlier committed omission. A final conflicting attempt cannot replace it. -/
def attempts (winner : Option String) : List Event :=
  [.failed (some "discarded"), .crash, .failed none, .crash, .commit winner,
   .crash, .commit (some fixture.result), .take, .request, .crash,
   .commit (some "late"), .request, .answer]

theorem differing_retries :
    let good := execute fixture (attempts (some fixture.result))
    let missing := execute fixture (attempts none)
    good.disk = (run fixture (start false) control).disk ∧ good.requests = 2 ∧
    missing.disk.parentAnswer = some "parent-result-unavailable" ∧
    missing.disk.history = [notice fixture true] := by decide

end H07.Durable.FamilyRetry
