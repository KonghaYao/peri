import H32.Methods

/-! A caller sees the chosen view and the preceding receipt, never the private
file. A policy returns a local view or asks for a Read before the next call.
Before a call, the environment may change the file without notifying the caller.
A full initial Read is included on nonempty runs. There is no terminal Read. -/
namespace H32.Flow

open Edit BatchCommit

abbrev Plan := Snapshot → Option Reply → Command
abbrev Policy := Snapshot → Command → Reply → Option Snapshot

structure Round where
  choose : Plan
  before : Snapshot → Snapshot := id

def always : Policy := fun _ _ _ => none
def keep : Policy := fun v _ _ => some v
def onError : Policy := fun v _ a => if a.toolError then none else some v
def replay : Policy := fun v q a =>
  if reply v q = a then some (reconstruct v q a) else none

@[simp] theorem replay_visible (v : Snapshot) (q : Command) :
    replay v q (reply v q) = some (after v q) := by simp [replay, reconstructed]

/-- Audit data is hidden from the caller. It determines both receipt and image. -/
structure Event where
  live : Snapshot
  request : Command
  deriving DecidableEq, Repr

def Event.ack (e : Event) := reply e.live e.request
def Event.result (e : Event) := after e.live e.request

structure Trace where
  log : List Event
  /-- Store the number of calls to the right so prepending a step costs O(1). -/
  reads : List (Nat × Snapshot)
  final : Snapshot
  deriving DecidableEq, Repr

/-- Positions of Reads, numbered by the one-based attempt they precede. -/
def Trace.readAt (t : Trace) := t.reads.map fun (right, _) => t.log.length - right

def Trace.errors (t : Trace) := t.log.countP fun e => e.ack.toolError
def Trace.mixed (t : Trace) := t.log.countP fun e => e.ack.mixed

def run (p : Policy) (live : Snapshot) (cached : Option Snapshot)
    (prev : Option Reply) : List Round → Trace
  | [] => ⟨[], [], live⟩
  | f :: fs =>
    let cur := f.before live
    let v := cached.getD cur
    let e : Event := ⟨cur, f.choose v prev⟩
    let t := run p e.result (p v e.request e.ack) (some e.ack) fs
    ⟨e :: t.log, if cached.isSome then t.reads else (fs.length,cur) :: t.reads, t.final⟩

def start (p : Policy) (s : Snapshot) (fs : List Round) := run p s none none fs

/-- Task acceptance is an external test. A mixed commit can be correct for a
relaxed goal and off target for a strict one. The caller cannot read this test. -/
inductive Verdict where
  | rejected | correct | wrong
  deriving DecidableEq, Repr

def judge (goal : Locator.Doc) (e : Event) : Verdict :=
  if e.ack.toolError then .rejected
  else if e.result.doc = goal then .correct else .wrong

theorem count_errors (t : Trace) :
    t.errors = t.log.countP (fun e => decide (execute e.live e.request = none)) := by
  have eq : (fun e : Event => e.ack.toolError) =
      fun e => decide (execute e.live e.request = none) := by
    funext e
    simp [Event.ack, Reply.toolError, reply]
    cases execute e.live e.request <;> rfl
  rw [Trace.errors, eq]

theorem error_free (t : Trace) :
    t.errors = 0 ↔ ∀ e ∈ t.log, Ready e.live e.request := by
  simp [Trace.errors, List.countP_eq_zero, Event.ack, Reply.toolError, ready_iff]

theorem length (p : Policy) (s : Snapshot) (v : Option Snapshot) (a : Option Reply)
    (fs : List Round) :
    (run p s v a fs).log.length = fs.length ∧
    (run p s v a fs).reads.length ≤ fs.length := by
  induction fs generalizing s v a with
  | nil => simp [run]
  | cons f fs ih =>
    let e : Event := ⟨f.before s, f.choose (v.getD (f.before s)) a⟩
    obtain ⟨len,bound⟩ := ih e.result (p (v.getD (f.before s)) e.request e.ack) (some e.ack)
    rw [run]
    simp only [List.length_cons]
    refine ⟨congrArg Nat.succ len, ?_⟩
    split
    · exact Nat.le_succ_of_le bound
    · exact Nat.succ_le_succ bound

theorem always_reads (s : Snapshot) (a : Option Reply) (fs : List Round) :
    (run always s none a fs).reads.length = fs.length := by
  induction fs generalizing s a with
  | nil => rfl
  | cons f fs ih => simp [run, always, ih]

/-- Read once initially, then exactly once for each earlier rejected call.
An error at the final attempt does not trigger a trailing Read. -/
theorem error_reads (s : Snapshot) (v : Option Snapshot) (a : Option Reply)
    (f : Round) (fs : List Round) :
    let t := run onError s v a (f :: fs)
    t.reads.length = (if v.isSome then 0 else 1) +
      t.log.dropLast.countP (fun e => e.ack.toolError) := by
  induction fs generalizing s v a f with
  | nil => cases v <;> simp [run]
  | cons g gs ih =>
    let e : Event := ⟨f.before s, f.choose (v.getD (f.before s)) a⟩
    let next := onError (v.getD (f.before s)) e.request e.ack
    have rec := ih e.result next (some e.ack) g
    let t := run onError e.result next (some e.ack) (g :: gs)
    have ne : t.log ≠ [] := by simp [t, run]
    have ev : (if next.isSome then 0 else 1) = e.ack.toolError.toNat := by
      unfold next onError
      cases e.ack.toolError <;> rfl
    change (if v.isSome then t.reads else ((g::gs).length,f.before s) :: t.reads).length =
      _ + (e :: t.log).dropLast.countP _
    rw [List.dropLast_cons_of_ne_nil ne, List.countP_cons]
    change t.reads.length = (if next.isSome then 0 else 1) + t.log.dropLast.countP _ at rec
    rw [ev] at rec
    cases hv : v.isSome <;> simp only [Bool.false_eq_true, ↓reduceIte, List.length_cons] <;>
      cases he : e.ack.toolError <;> simp [he] at rec ⊢ <;> omega

def quiet (f : Plan) : Round := ⟨f,id⟩

/-- Starting with a matching full view, local execution reconstructs the next
state even on rejection or partial success. The induction carries the preceding
receipt, so adaptive continuations use exactly the same requests. -/
private theorem replay_aux (s : Snapshot) (a : Option Reply) (ps : List Plan) :
    let full := run always s none a (ps.map quiet)
    run replay s (some s) a (ps.map quiet) = {full with reads := []} := by
  induction ps generalizing s a with
  | nil => rfl
  | cons f ps ih =>
    simp only [List.map_cons, run, quiet, id, Option.getD_some, Option.getD_none,
      Event.ack, Event.result, replay_visible, always]
    exact congrArg (fun t : Trace => Trace.mk (⟨s,f s a⟩ :: t.log) t.reads t.final)
      (ih (after s (f s a)) (some (reply s (f s a))))

/-- Equality of log and final state preserves every later scoring function
of the actual calls, replies and images, including error and mixed counts. -/
theorem equivalent (s : Snapshot) (ps : List Plan) :
    start replay s (ps.map quiet) =
      {start always s (ps.map quiet) with reads := if ps.isEmpty then [] else [(ps.length-1,s)]} := by
  cases ps with
  | nil => rfl
  | cons f ps =>
    simp only [start, List.map_cons, run, quiet, id, Option.getD_none,
      Event.ack, Event.result, replay_visible, replay_aux, always, List.length_map]
    rfl

end H32.Flow

/-! At a decision point, the observation may include a cached window,
history, and receipts. The task decides which next requests are safe. -/
namespace H32.Information

variable {S Q O V : Type} (possible : S → Prop) (good : S → Q → Prop) (see : S → O)

def Sufficient : Prop :=
  ∃ choose : O → Q, ∀ s, possible s → good s (choose (see s))

/-- A safe action common to each reachable observation class suffices.
The arbitrary default on unreachable observations is never executed. -/
theorem sufficient_iff [Nonempty Q] :
    Sufficient possible good see ↔
      ∀ s, possible s → ∃ q, ∀ t, possible t → see t = see s → good t q := by
  constructor
  · rintro ⟨choose, safe⟩ s _
    exact ⟨choose (see s), fun t ht eq => eq ▸ safe t ht⟩
  · intro h
    have choices : ∀ o, ∃ q, ∀ t, possible t → see t = o → good t q := by
      intro o
      by_cases visible : ∃ s, possible s ∧ see s = o
      · obtain ⟨s, hs, rfl⟩ := visible
        exact h s hs
      · exact ⟨Classical.choice inferInstance, fun t ht e => (visible ⟨t, ht, e⟩).elim⟩
    obtain ⟨choose, safe⟩ := Classical.axiomOfChoice choices
    exact ⟨choose, fun s hs => safe _ s hs rfl⟩

/-- A more informative view cannot destroy a previously safe decision. -/
theorem refine_view [Nonempty Q] (more : S → V)
    (finer : ∀ s, possible s → ∀ t, possible t → more t = more s → see t = see s)
    (ok : Sufficient possible good see) : Sufficient possible good more := by
  apply (sufficient_iff ..).mpr
  intro s hs
  obtain ⟨q, safe⟩ := (sufficient_iff ..).mp ok s hs
  exact ⟨q, fun t ht eq => safe t ht (finer s hs t ht eq)⟩

theorem conflict {a b : S} (ha : possible a) (hb : possible b)
    (same : see a = see b) (disjoint : ∀ q, good a q → good b q → False) :
    ¬ Sufficient possible good see := by
  rintro ⟨choose, safe⟩
  exact disjoint _ (safe a ha) (same.symm ▸ safe b hb)

open Edit BatchCommit

/-- The goal is supplied by the task. It is never sent to the method. -/
def achieves (goal : Snapshot → Locator.Doc) (s : Snapshot) (q : Command) :=
  (reply s q).wrote = true ∧ (after s q).doc = goal s

/-- For the versioned batch protocol even an unchanged file body is not
enough. The evidence must identify the base among possible states AND the
goal must admit at least one publishable encoding there. -/
theorem batch_iff (states : Snapshot → Prop) (view : Snapshot → O)
    (goal : Snapshot → Locator.Doc) :
    Sufficient states
      (fun s (q : Snapshot × BatchResolve.Request) => achieves goal s (.batch q.1 q.2)) view ↔
      (∀ s, states s → ∃ xs, achieves goal s (.batch s xs)) ∧
      ∀ s t, states s → states t → view t = view s → t = s := by
  have base {s b : Snapshot} {xs : BatchResolve.Request}
      (h : achieves goal s (.batch b xs)) : s = b :=
    ((ready_iff ..).mp h.1 : s = b ∧ _).1
  constructor
  · rintro ⟨choose, ok⟩
    constructor
    · intro s hs
      refine ⟨(choose (view s)).2, ?_⟩
      have h := ok s hs
      dsimp only at h
      rwa [← base h] at h
    · intro s t hs ht eq
      have h := ok t ht
      rw [eq] at h
      exact (base h).trans (base (ok s hs)).symm
  · rintro ⟨achievable, identifies⟩
    letI : Nonempty (Snapshot × BatchResolve.Request) := ⟨(⟨0,[]⟩,[])⟩
    apply (sufficient_iff ..).mpr
    intro s hs
    obtain ⟨xs,h⟩ := achievable s hs
    exact ⟨(s,xs), fun t ht eq => (identifies s t hs ht eq).symm ▸ h⟩

end H32.Information
