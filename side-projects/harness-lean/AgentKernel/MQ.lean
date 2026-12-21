import Init

/-! Projection of a serial storage transaction for one fixed message ID.
A valid session and decodable rows are assumed. The SQLite path is restricted
to successful conditional writes under BEGIN IMMEDIATE. Rollback projects an
aborted transaction starting at this cell. History deletion is out of scope. -/

namespace AgentKernel.MQ

/-- The model restricts user input to prompts. Terminal denotes a background
SystemReminder from one of the four completion sources requiring processing. Other denotes the remaining non-user cases. -/
inductive Kind where
  | terminal | userPrompt | other
  deriving DecidableEq, Repr

/-- Tokens stand for equality classes of threads, normalized payloads and
the remaining columns compared by mq_enqueue_fact (including source/policy).
The stamp is deliberately absent from this comparison. -/
structure Body where
  thread : Nat
  payload : Nat
  metadata : Nat
  kind : Kind
  deriving DecidableEq, Repr

structure Row where
  body : Body
  stamp : Nat
  deriving DecidableEq, Repr

/-- An independent history writer may introduce both facts for one ID. -/
structure Cell where
  pending : Option Row
  history : Option (Nat × Nat)
  deriving DecidableEq, Repr

def empty : Cell := ⟨none, none⟩

inductive Op where
  | enqueue (body : Body) (stamp : Nat)
  | receive (thread stamp : Nat) (suppress : Bool)
  | cancel (thread : Nat)
  | external (thread payload : Nat)
  | rollback
  deriving DecidableEq, Repr

inductive Result where
  | inserted | existing | alreadyHandedOff | conflict
  | committed (body : Body)
  | alreadyPresent | suppressed | missing
  | cancelled | notFound | forbidden
  | written | unchanged | rolledBack
  deriving DecidableEq, Repr

/-- Enqueue examines history first. Receive checks the selected watermark
against the actual row and uses the actual row's contents. Cancel checks
the pending row first. External models an insert-if-absent history writer. -/
def step (s : Cell) (o : Op) : Cell × Result :=
  match o with
  | .enqueue b stamp =>
    match s.history with
    | some (owner, payload) =>
      if owner ≠ b.thread ∨ (b.kind = .userPrompt ∧ payload ≠ b.payload) then
        (s, .conflict)
      else (s, .alreadyHandedOff)
    | none =>
      match s.pending with
      | some r => if r.body = b then (s, .existing) else (s, .conflict)
      | none => (⟨some ⟨b, stamp⟩, none⟩, .inserted)
  | .receive thread stamp suppress =>
    match s.pending with
    | none => (s, .missing)
    | some r =>
      if r.body.thread ≠ thread ∨ r.stamp ≠ stamp then (s, .missing)
      else if suppress then (⟨none, s.history⟩, .suppressed)
      else
        match s.history with
        | none => (⟨none, some (r.body.thread, r.body.payload)⟩, .committed r.body)
        | some fact =>
          if fact = (r.body.thread, r.body.payload) then (⟨none, s.history⟩, .alreadyPresent)
          else (⟨none, s.history⟩, .conflict)
  | .cancel thread =>
    match s.pending with
    | none =>
      match s.history with
      | some (owner, _) => if owner = thread then (s, .alreadyHandedOff) else (s, .notFound)
      | none => (s, .notFound)
    | some r =>
      if r.body.thread ≠ thread then (s, .notFound)
      else if r.body.kind = .userPrompt then (⟨none, s.history⟩, .cancelled)
      else (s, .forbidden)
  | .external thread payload =>
    match s.history with
    | none => (⟨s.pending, some (thread, payload)⟩, .written)
    | some _ => (s, .unchanged)
  | .rollback => (s, .rolledBack)

theorem persists (s : Cell) (o : Op) (h : s.history.isSome = true) :
    (step s o).1.history = s.history := by
  rcases s with ⟨p, _ | ⟨t, v⟩⟩
  · contradiction
  cases o <;> cases p <;> simp only [step] <;> repeat' first | rfl | split

/-- Only a non-suppressing Receive matching the actual row can commit. -/
theorem committed_from {s : Cell} {o : Op} {b : Body} (h : (step s o).2 = .committed b) :
    s.history = none ∧ ∃ stamp, s.pending = some ⟨b, stamp⟩ ∧ o = .receive b.thread stamp false := by
  cases o <;> simp only [step] at h <;> (repeat' first | contradiction | split at h)
  rename_i r _ _ _ _ _
  cases r
  simp_all

theorem committed {s : Cell} {o : Op} {b : Body} (h : (step s o).2 = .committed b) :
    s.history = none ∧ (step s o).1.history = some (b.thread, b.payload) ∧
      (step s o).1.pending = none := by
  obtain ⟨hh, stamp, hp, rfl⟩ := committed_from h
  simp [step, hh, hp]

/-- Repeating an enqueue without intervening writes is idempotent on storage.
The disposition can change from Inserted to Existing. -/
theorem retry (s : Cell) (b : Body) (first next : Nat) :
    let after := (step s (.enqueue b first)).1
    (step after (.enqueue b next)).1 = after := by
  rcases s with ⟨p, _ | ⟨t, v⟩⟩ <;> cases p <;> simp [step, apply_ite Prod.fst]

theorem existing (b : Body) (old fresh : Nat) :
    step ⟨some ⟨b, old⟩, none⟩ (.enqueue b fresh) =
      (⟨some ⟨b, old⟩, none⟩, .existing) := by
  simp [step]

theorem pending_conflict {b c : Body} (old fresh : Nat) (h : b ≠ c) :
    step ⟨some ⟨b, old⟩, none⟩ (.enqueue c fresh) =
      (⟨some ⟨b, old⟩, none⟩, .conflict) := by
  simp [step, h]

/-- History takes precedence even when a pending row also exists. -/
theorem already_handed_off (p : Option Row) (b : Body) (payload fresh : Nat)
    (h : b.kind = .userPrompt → payload = b.payload) :
    step ⟨p, some (b.thread, payload)⟩ (.enqueue b fresh) =
      (⟨p, some (b.thread, payload)⟩, .alreadyHandedOff) := by
  by_cases k : b.kind = .userPrompt
  · simp [step, k, h k]
  · simp [step, k]

theorem history_conflict (p : Option Row) (b : Body) (owner payload fresh : Nat)
    (h : owner ≠ b.thread ∨ (b.kind = .userPrompt ∧ payload ≠ b.payload)) :
    step ⟨p, some (owner, payload)⟩ (.enqueue b fresh) =
      (⟨p, some (owner, payload)⟩, .conflict) := by
  simp only [step, if_pos h]

theorem stale (r : Row) (hist : Option (Nat × Nat)) (thread stamp : Nat)
    (suppress : Bool) (h : r.body.thread ≠ thread ∨ r.stamp ≠ stamp) :
    step ⟨some r, hist⟩ (.receive thread stamp suppress) =
      (⟨some r, hist⟩, .missing) := by
  simp only [step, if_pos h]

theorem suppressed (r : Row) (hist : Option (Nat × Nat)) :
    step ⟨some r, hist⟩ (.receive r.body.thread r.stamp true) =
      (⟨none, hist⟩, .suppressed) := by
  simp [step]

theorem already_present (r : Row) :
    let fact := (r.body.thread, r.body.payload)
    step ⟨some r, some fact⟩ (.receive r.body.thread r.stamp false) =
      (⟨none, some fact⟩, .alreadyPresent) := by
  simp [step]

theorem receive_conflict (r : Row) (fact : Nat × Nat)
    (h : fact ≠ (r.body.thread, r.body.payload)) :
    step ⟨some r, some fact⟩ (.receive r.body.thread r.stamp false) =
      (⟨none, some fact⟩, .conflict) := by
  simp [step, h]

theorem cancel_user (r : Row) (hist : Option (Nat × Nat)) (h : r.body.kind = .userPrompt) :
    step ⟨some r, hist⟩ (.cancel r.body.thread) = (⟨none, hist⟩, .cancelled) := by
  simp [step, h]

theorem cancel_terminal (r : Row) (hist : Option (Nat × Nat)) (h : r.body.kind = .terminal) :
    step ⟨some r, hist⟩ (.cancel r.body.thread) = (⟨some r, hist⟩, .forbidden) := by
  simp [step, h]

theorem rollback_unchanged (s : Cell) : step s .rollback = (s, .rolledBack) := rfl

/-- A successful handoff and its replay are reachable from an empty cell
for every body and every pair of stamps. -/
theorem insert_commit_replay (b : Body) (first next : Nat) :
    let q := step empty (.enqueue b first)
    let c := step q.1 (.receive b.thread first false)
    q.2 = .inserted ∧ c = (⟨none, some (b.thread, b.payload)⟩, .committed b) ∧
      step c.1 (.enqueue b next) = (c.1, .alreadyHandedOff) := by
  simp [empty, step]

/-- Cancellation and reinsertion with the *same* stamp can fool a reader.
The selected old body had payload 1. The actual body with payload 2 wins.
This witnesses a model boundary, not an observed clock collision. -/
theorem stamp_reuse :
    let old : Body := ⟨0, 1, 0, .userPrompt⟩
    let fresh : Body := ⟨0, 2, 0, .userPrompt⟩
    let first := (step empty (.enqueue old 7)).1
    let cleared := (step first (.cancel old.thread)).1
    let second := (step cleared (.enqueue fresh 7)).1
    first.pending = some ⟨old, 7⟩ ∧ old.payload ≠ fresh.payload ∧
      step second (.receive old.thread 7 false) = (⟨none, some (0, 2)⟩, .committed fresh) ∧
      step second (.receive old.thread 7 true) = (empty, .suppressed) := by
  decide

end AgentKernel.MQ
