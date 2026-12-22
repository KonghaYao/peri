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

/-! One fixed changed index, with the rest of each possible file preserved.
This is a positional goal, not a cross-version object identity claim. -/
namespace H32.Continuation

open Locator Edit Information BatchCommit

variable {O : Type} {states : Snapshot → Prop} {view : Snapshot → O} {i v : Nat}

def target (i v : Nat) (s : Snapshot) := s.doc.set i v
def Changes (states : Snapshot → Prop) (i v : Nat) :=
  ∀ s, states s → ∃ old, s.doc[i]? = some old ∧ old ≠ v

def Safe {A : Type} (states : Snapshot → Prop) (view : Snapshot → O)
    (i v : Nat) (request : A → Command) :=
  Sufficient states (fun s a => achieves (target i v) s (request a)) view

def Shared {A : Type} (states : Snapshot → Prop) (view : Snapshot → O)
    (test : Snapshot → A → Prop) :=
  ∀ s, states s → ∃ a, ∀ t, states t → view t = view s → test t a

private theorem located {A : Type} [Nonempty A] (ok : Changes states i v)
    (request : A → Command) (pick : Snapshot → A → Option Nat)
    (law : ∀ s a, execute s (request a) = write s (put s.doc (pick s a) v)) :
    Safe states view i v request ↔ Shared states view (fun s a => pick s a = some i) := by
  rw [Safe, sufficient_iff, Shared]
  refine forall_congr' fun s => imp_congr_right fun _ => exists_congr fun a =>
    forall_congr' fun t => imp_congr_right fun ht => imp_congr_right fun _ => ?_
  obtain ⟨old, atI, changed⟩ := ok t ht
  rw [← correct_iff atI changed]
  simp only [achieves, reply, after, law, target]
  cases put t.doc (pick t a) v <;> simp [write]

abbrev Query := Doc × Nat
def exact (v : Nat) (p : Query) : Command := .claude ⟨p.1,p.2,v⟩
def hunk (v : Nat) (p : Query) : Command := .codex [⟨p.1,p.2,v⟩]

theorem exact_iff (ok : Changes states i v) :
    Safe states view i v (exact v) ↔
      Shared states view (fun s (p : Query) => unique s.doc p.1 p.2 = some i) :=
  located ok _ _ (fun _ _ => rfl)

theorem hunk_iff (ok : Changes states i v) :
    Safe states view i v (hunk v) ↔
      Shared states view (fun s (p : Query) => first s.doc p.1 0 p.2 = some i) :=
  located ok _ _ (fun _ _ => singleton ..)

def Knows {A : Type} (states : Snapshot → Prop) (view : Snapshot → O)
    (field : Snapshot → A) :=
  ∀ s t, states s → states t → view t = view s → field t = field s

theorem row_iff (ok : Changes states i v) :
    Safe states view i v (fun tag => .row i tag v) ↔
      Knows states view (fun s => s.doc[i]?) := by
  rw [located ok _ (fun s tag => row id s.doc i tag) (fun _ _ => rfl)]
  simp only [Shared, row_valid, id, exists_eq_right]
  constructor
  · intro h s t hs ht e
    obtain ⟨tag, all⟩ := h s hs
    exact (all t ht e).trans (all s hs rfl).symm
  · intro h s hs
    obtain ⟨x, eq, _⟩ := ok s hs
    exact ⟨x, fun t ht e => (h s t hs ht e).trans eq⟩

theorem snapshot_iff (ok : Changes states i v) :
    Safe states view i v (fun doc => .snapshot doc i v) ↔
      Knows states view Snapshot.doc := by
  rw [located ok _ (fun s doc => snapshot doc s.doc i) (fun _ _ => rfl)]
  simp only [Shared, resolved_snapshot]
  constructor
  · intro h s t hs ht e
    obtain ⟨doc, all⟩ := h s hs
    exact (all t ht e).1.symm.trans (all s hs rfl).1
  · intro h s hs
    refine ⟨s.doc, fun t ht e => ⟨(h s t hs ht e).symm, ?_⟩⟩
    obtain ⟨_, eq, _⟩ := ok t ht
    exact (List.getElem?_eq_some_iff.mp eq).choose

/-- Sufficiency allows a full-file exact pair. A bounded encoding budget
may rule that witness out; the result does not bound its token cost. -/
theorem versioned_iff (ok : Changes states i v) :
    Safe states view i v (fun p : Snapshot × BatchResolve.Request => .batch p.1 p.2) ↔
      Knows states view id := by
  rw [Safe, batch_iff]
  suffices ∀ s, states s → ∃ xs, achieves (target i v) s (.batch s xs) from
    and_iff_right this
  intro s hs
  obtain ⟨_, eq, _⟩ := ok s hs
  have lt := (List.getElem?_eq_some_iff.mp eq).choose
  have only (j : Nat) (h : (s.doc.drop j).take s.doc.length = s.doc) : j = 0 := by
    have len := congrArg List.length h
    simp only [List.length_take, List.length_drop] at len
    omega
  let xs := [(s.doc,target i v s)]
  have good : BatchResolve.prepare s.doc xs = some (target i v s) := by
    apply (BatchResolve.prepare_iff ..).mpr
    refine ⟨by simp [xs], [⟨[],s.doc,target i v s⟩], [], rfl, by simp [Splice.render],
      ?_, by simp [Splice.render]⟩
    intro p hp
    obtain rfl := List.mem_singleton.mp hp
    exact ⟨List.length_pos_iff.mp (by change 0 < s.doc.length; omega), ⟨0, by simp⟩,
      fun j k a b => (only j a).trans (only k b).symm⟩
  refine ⟨xs, ?_⟩
  have pub := (Partial.strict s s xs (Option.isSome_iff_exists.mpr ⟨_,good⟩)).2
  simp [achieves, reply, after, execute, pub, good, publish]

/-- Existence of a safe command, with no bound on context or price. -/
theorem exact_to_hunk (ok : Changes states i v)
    (h : Safe states view i v (exact v)) : Safe states view i v (hunk v) := by
  refine (hunk_iff ok).mpr fun s hs => ?_
  obtain ⟨p, g⟩ := (exact_iff ok).mp h s hs
  exact ⟨p, fun t ht e => unique_implies_first (g t ht e)⟩

theorem hunk_to_row (ok : Changes states i v)
    (h : Safe states view i v (hunk v)) : Safe states view i v (fun tag => .row i tag v) := by
  refine (row_iff ok).mpr fun s t hs ht e => ?_
  obtain ⟨p, g⟩ := (hunk_iff ok).mp h s hs
  have atI (x) (hx : states x) (a : view x = view s) :=
    ((candidate_iff ..).mp ((first_iff ..).mp (g x hx a)).1).2.2
  exact (atI t ht e).trans (atI s hs rfl).symm

/-- The sufficient request can carry the entire preceding prefix as context.
A cap could exclude it. Only the chosen row is replaced in a hunk. -/
theorem snapshot_to_hunk (ok : Changes states i v)
    (h : Safe states view i v (fun doc => .snapshot doc i v)) : Safe states view i v (hunk v) := by
  refine (hunk_iff ok).mpr fun s hs => ?_
  obtain ⟨x, atI, _⟩ := ok s hs
  have lt := (List.getElem?_eq_some_iff.mp atI).choose
  refine ⟨(s.doc.take i, x), fun t ht e => ?_⟩
  change first t.doc (s.doc.take i) 0 x = some i
  rw [(show t.doc = s.doc from (snapshot_iff ok).mp h s t hs ht e), first_iff]
  constructor
  · simp [candidate_iff, Nat.min_eq_left (Nat.le_of_lt lt), atI]
  · intro j hj
    simpa [Nat.min_eq_left (Nat.le_of_lt lt)] using ((candidate_iff ..).mp hj).1

theorem versioned_to_snapshot (ok : Changes states i v)
    (h : Safe states view i v (fun p : Snapshot × BatchResolve.Request => .batch p.1 p.2)) :
    Safe states view i v (fun doc => .snapshot doc i v) :=
  (snapshot_iff ok).mpr fun s t hs ht e => congrArg Snapshot.doc ((versioned_iff ok).mp h s t hs ht e)

/-- A single observation can hide the revision, the text, or both. -/
abbrev blind (_ : Snapshot) := ()

theorem duplicate_head :
    let S := fun s : Snapshot => s.doc = [1,1]
    Changes S 0 2 ∧ Safe S blind 0 2 (fun doc => .snapshot doc 0 2) ∧
      ¬ Safe S blind 0 2 (exact 2) ∧
      ¬ Safe S blind 0 2 (fun p : Snapshot × BatchResolve.Request => .batch p.1 p.2) := by
  intro S
  have ok : Changes S 0 2 := fun s hs => ⟨1, by rw [show s.doc = [1,1] from hs]; rfl, by decide⟩
  refine ⟨ok, (snapshot_iff ok).mpr (fun _ _ a b _ => b.trans a.symm), ?_, ?_⟩
  · intro h
    obtain ⟨⟨c,x⟩,g⟩ := (exact_iff ok).mp h ⟨0,[1,1]⟩ rfl
    have u : unique [1,1] c x = some 0 := g ⟨0,[1,1]⟩ rfl rfl
    have mem := (candidate_iff ..).mp ((unique_iff ..).mp u).1
    simp at mem
    obtain ⟨rfl, _, rfl⟩ := mem; contradiction
  · intro h
    have bad := (versioned_iff ok).mp h ⟨0,[1,1]⟩ ⟨1,[1,1]⟩ rfl rfl rfl
    contradiction

theorem differing_tail :
    let S := fun s : Snapshot => s.doc = [1] ∨ s.doc = [1,2]
    Changes S 0 2 ∧ Safe S blind 0 2 (exact 2) ∧
      ¬ Safe S blind 0 2 (fun doc => .snapshot doc 0 2) := by
  intro S
  have ok : Changes S 0 2 := fun s hs => ⟨1, by rcases hs with h|h <;> rw [h] <;> rfl, by decide⟩
  refine ⟨ok, (exact_iff ok).mpr ?_, fun h => ?_⟩
  · refine fun _ _ => ⟨([],1), fun t ht _ => ?_⟩
    rcases ht with h|h <;> rw [h] <;> rfl
  · have bad := (snapshot_iff ok).mp h ⟨0,[1]⟩ ⟨0,[1,2]⟩ (.inl rfl) (.inr rfl) rfl
    contradiction

theorem differing_prefix :
    let S := fun s : Snapshot => s.doc = [1,1] ∨ s.doc = [2,1]
    Changes S 1 2 ∧ Safe S blind 1 2 (fun tag => .row 1 tag 2) ∧ ¬ Safe S blind 1 2 (hunk 2) := by
  intro S
  have ok : Changes S 1 2 := fun s hs => ⟨1, by rcases hs with h|h <;> rw [h] <;> rfl, by decide⟩
  refine ⟨ok, (row_iff ok).mpr ?_, fun h => ?_⟩
  · intro s t hs ht _
    rcases hs with a|a <;> rcases ht with b|b <;> simp [a,b]
  · obtain ⟨⟨c,x⟩,g⟩ := (hunk_iff ok).mp h ⟨0,[1,1]⟩ (.inl rfl)
    have f : first [1,1] c 0 x = some 1 := g ⟨0,[1,1]⟩ (.inl rfl) rfl
    have l : first [2,1] c 0 x = some 1 := g ⟨0,[2,1]⟩ (.inr rfl) rfl
    have a := (candidate_iff ..).mp ((first_iff ..).mp f).1
    have b := (candidate_iff ..).mp ((first_iff ..).mp l).1
    cases c <;> simp at a b
    · subst x; contradiction
    · have := a.2.1.1.trans b.2.1.1.symm
      contradiction

end H32.Continuation
