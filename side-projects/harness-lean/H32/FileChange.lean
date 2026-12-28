import AgentKernel.Dispatch
import H32.FileChange.Observation
import H32.FileChange.Parallel
import H32.FileChange.TaskCost

/-! File Change Task. A controller sees its own exchanges only. Tests and
milestones are chosen before execution. Only explicitly requested checks
expose a result. Audit frames and environmental transitions stay private. -/
namespace H32.FileChange

open Locator (Doc)

inductive Editor where
  | off | claude | hashline | codex | exact
  deriving DecidableEq, Repr

/-- Fix one competing native editor for the entire run. Project-level
create, delete and copy operations are common capabilities. -/
structure Profile where
  editor : Editor
  shell : Bool := false
  deriving DecidableEq, Repr

def Profile.supports (p : Profile) : Tool → Bool
  | .literal .. | .edit (.claude _) => p.editor == .claude
  | .edit (.row ..) | .edit (.snapshot ..) => p.editor == .hashline
  | .edit (.codex _) => p.editor == .codex
  | .edit (.strict ..) | .edit (.batch ..) => p.editor == .exact
  | .bash _ => p.shell

theorem exclusive (p : Profile) (old new : Doc) (all : Bool) (i t v : Nat) :
    ¬ (p.supports (.literal old new all) ∧ p.supports (.edit (.row i t v))) := by
  cases p with | mk e b => cases e <;> simp [Profile.supports]

inductive Test where
  | body (p : Path) (expected : Option Doc)
  | same (p q : Path)
  | version (p rev : Nat)
  deriving DecidableEq, Repr

def Test.holds (s : Project) : Test → Bool
  | .body p x => (s p).body == x
  | .same p q => (s p).body.isSome && (s p).body == (s q).body
  | .version p v => (s p).rev == v

def Test.paths : Test → List Path
  | .body p _ | .version p _ => [p]
  | .same p q => [p,q]

inductive Request where
  | read (queries : List Query)
  | submit (jobs : List Job)
  | verify (tests : List Test)
  deriving DecidableEq, Repr

inductive Answer where
  | read (results : List Evidence)
  | submit (receipts : List Ack)
  | verify (passed : Bool)
  deriving DecidableEq, Repr

/-- The request is stored with its answer. Partial evidence cannot be
confused with a full-file read. A submit round is a wave of independent
jobs. One job, in contrast, can publish several files atomically. -/
abbrev Exchange := Request × Answer
abbrev History := List Exchange
abbrev Controller := History → Option Request

def Request.answer (s : Project) : Request → Answer
  | .read qs => .read (observeAll qs s)
  | .submit js => .submit ((Parallel.reported s js).map Prod.snd)
  | .verify ts => .verify (ts.all (Test.holds s))

def Request.effect (s : Project) : Request → Project
  | .submit js => Parallel.finish s js
  | _ => s

/-- An observed read, an actual boundary state and a passed verification
are distinct requirements. One exchange consumes at most one milestone. -/
inductive Mark where
  | read (query : Query) (expected : Evidence)
  | state (tests : List Test)
  | checked (tests : List Test)
  deriving DecidableEq, Repr

structure Task where
  readable : List Path
  writable : List Path
  goals : List Test
  invariant : List Test := []
  milestones : List Mark := []
  finalCheck : List Test := []
  deriving DecidableEq, Repr

/-- Identity tags are a Hashline-specific read capability. Plain
windows and searches are shared across profiles. -/
def Profile.canRead (p : Profile) : ReadMode → Bool
  | .tags _ => p.editor == .hashline
  | _ => true

def Task.allows (t : Task) (p : Profile) : Request → Bool
  | .read qs => !qs.isEmpty && qs.all (fun q => t.readable.contains q.path && p.canRead q.mode)
  | .verify ts => !ts.isEmpty && (ts.flatMap Test.paths).all t.readable.contains
  | .submit js =>
    !js.isEmpty && decide (js.Pairwise Parallel.Independent) &&
      js.all fun j =>
        j.deps.all t.readable.contains && j.writes.all t.writable.contains &&
        j.changes.all fun c =>
          match c.op with
          | .modify tool => p.supports tool
          | _ => true

open AgentKernel.Dispatch in
/-- When projecting an RCRA dispatch into task requests, decode the
effective (possibly rewritten) call. Neither the kernel's decision nor
the task's admission rule can be skipped. -/
def Task.admitted (t : Task) (p : Profile) (decode : Call → Option Request) (b : Batch) :=
  (dispatch b).filterMap fun g => (decode g.applied).filter (t.allows p)

open AgentKernel.Dispatch in
theorem admission (t : Task) (p : Profile) (decode : Call → Option Request) (b : Batch) :
    (t.admitted p decode b).length ≤ b.calls.length ∧
      ∀ r ∈ t.admitted p decode b, t.allows p r ∧
        ∃ g, Authorized b g ∧ decode g.applied = some r := by
  constructor
  · apply Nat.le_trans (List.length_filterMap_le _ _)
    simpa [dispatch] using (ready_sublist b b.calls).length_le
  · intro r hr
    obtain ⟨g,hg,ok⟩ := List.mem_filterMap.mp hr
    simp only [Option.filter_eq_some] at ok
    exact ⟨ok.2, g, batch_authorized b g hg, ok.1⟩

theorem scope (t : Task) (p : Profile) (s : Project) (r : Request)
    (admitted : t.allows p r) (i : Path) (outside : i ∉ t.writable) :
    Request.effect s r i = s i := by
  cases r with
  | read | verify => rfl
  | submit js =>
    apply Parallel.outside
    intro j hj hi
    have h := List.all_eq_true.mp (Bool.and_eq_true_iff.mp admitted).2 j hj
    have ok := List.all_eq_true.mp (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp h).1).2 i hi
    exact outside (by simpa using ok)

structure Frame where
  live : Project
  request : Request

def Frame.after (f : Frame) := Request.effect f.live f.request
def Frame.exchange (f : Frame) : Exchange := (f.request,Request.answer f.live f.request)

def Frame.witness (f : Frame) : Mark → Bool
  | .read q e =>
    match f.request with
    | .read qs => qs.contains q && q.observe f.live == e
    | _ => false
  | .state ts => ts.all (Test.holds f.after)
  | .checked ts => f.exchange == (.verify ts, .verify true)

def witnesses : List Frame → List Mark → Bool
  | _, [] => true
  | [], _ :: _ => false
  | f :: fs, m :: ms => witnesses fs (if f.witness m then ms else m::ms)

/-- No unobserved partially published state may violate a hard invariant.
Every possible intermediate cut matters, even if no Read was requested. -/
def Frame.safe (t : Task) (f : Frame) :=
  let inv := fun s => t.invariant.all (Test.holds s)
  match f.request with
  | .submit js => if t.invariant.isEmpty then true else Parallel.allCuts inv f.live js
  | _ => inv f.live

inductive Stop where
  | done | blocked | exhausted | invalidWorld
  deriving DecidableEq, Repr

structure Trace where
  frames : List Frame
  final : Project
  stop : Stop

structure World where
  initial : Project
  before : Nat → Project → Project := fun _ s => s

/-- External writers must share the per-path revision discipline. A
change, including deletion or recreation, cannot reuse a revision. Only
the task's readable paths can supply evidence for an admitted request. -/
def Task.validStep (t : Task) (s u : Project) : Bool :=
  t.readable.all fun i => decide (s i = u i ∨ (s i).rev < (u i).rev)

theorem tracked (t : Task) (s u : Project) (ok : t.validStep s u)
    (i : Path) (inside : i ∈ t.readable) (same : (s i).rev = (u i).rev) : s i = u i := by
  have step := of_decide_eq_true (List.all_eq_true.mp ok i inside)
  exact step.resolve_right (Nat.not_lt_of_ge (Nat.le_of_eq same.symm))

/-- The next request is selected before any hidden intervention. A policy
that would continue beyond the budget never counts as completed. -/
def loop (t : Task) (p : Profile) (choose : Controller) (w : World) :
    Nat → Project → History → Trace
  | 0, s, h => ⟨[],s,if (choose h).isNone then .done else .exhausted⟩
  | n+1, s, h =>
    match choose h with
    | none => ⟨[],s,.done⟩
    | some r =>
      if t.allows p r then
        let f : Frame := ⟨w.before h.length s,r⟩
        if t.validStep s f.live then
          let tail := loop t p choose w n f.after (h ++ [f.exchange])
          ⟨f :: tail.frames,tail.final,tail.stop⟩
        else ⟨[],s,.invalidWorld⟩
      else ⟨[],s,.blocked⟩

structure Strategy where
  tools : Profile
  choose : Controller

def Strategy.run (a : Strategy) (t : Task) (w : World) (fuel : Nat) :=
  loop t a.tools a.choose w fuel w.initial []

/-- Only `feasible` calls this postcondition, on the generated run. -/
private def Trace.accepted (x : Trace) (t : Task) (w : World) :=
  x.stop == .done && t.invariant.all (Test.holds w.initial) &&
  x.frames.all (Frame.safe t) && t.goals.all (Test.holds x.final) &&
  witnesses x.frames t.milestones &&
  (t.finalCheck.isEmpty ||
    x.frames.getLast?.any (fun f => f.witness (.checked t.finalCheck)))

/-- A tariff is fixed across candidates. Input includes earlier public
exchanges to attribute retries. Charge each submit job with its own receipt. -/
structure Tariff where
  exposure : Profile → Nat
  read : History → List Query → List Evidence → Cost.Charge
  job : History → Job → Ack → Cost.Charge
  verify : History → List Test → Bool → Cost.Charge

def Frame.charges (f : Frame) (rate : Tariff) (h : History) : List Cost.Charge :=
  match f.request with
  | .read qs => [rate.read h qs (observeAll qs f.live)]
  | .verify ts => [rate.verify h ts (ts.all (Test.holds f.live))]
  | .submit js => (Parallel.reported f.live js).map fun (j,a) => rate.job h j a

def ledger (rate : Tariff) : History → List Frame → List (List Cost.Charge)
  | _, [] => []
  | h, f::fs => f.charges rate h :: ledger rate (h ++ [f.exchange]) fs

def Trace.total (x : Trace) (rate : Tariff) (p : Profile) :=
  Cost.plan (rate.exposure p) (ledger rate [] x.frames)

/-- Worst case over a nonempty list of declared worlds under a single
policy. No choosing a different strategy after seeing the hidden state. -/
def feasible (t : Task) (ws : List World) (fuel : Nat) (a : Strategy) :=
  !ws.isEmpty && ws.all fun w => (a.run t w fuel).accepted t w

def worst (t : Task) (ws : List World) (fuel : Nat) (rate : Tariff)
    (metric : Cost.Total → Nat) (a : Strategy) :=
  (ws.map fun w => metric ((a.run t w fuel).total rate a.tools)).foldl max 0

def optimum (t : Task) (ws : List World) (fuel : Nat) (rate : Tariff)
    (metric : Cost.Total → Nat) (plans : List Strategy) :=
  Cost.best (feasible t ws fuel) (worst t ws fuel rate metric) plans

theorem robust (t : Task) (ws : List World) (fuel : Nat) (rate : Tariff)
    (metric : Cost.Total → Nat) (plans : List Strategy) (n : Nat) :
    optimum t ws fuel rate metric plans = some n ↔
      (∃ a ∈ plans, feasible t ws fuel a ∧ worst t ws fuel rate metric a = n) ∧
      ∀ a ∈ plans, feasible t ws fuel a → n ≤ worst t ws fuel rate metric a :=
  Cost.optimal _ _ _ _

/-- Same observation class must admit a job in the chosen capability
set, not just an abstract operation from any editor. -/
theorem reuse_iff {V : Type} (t : Task) (p : Profile) (possible : Project → Prop)
    (see : Project → V) (post : Project → Project → Prop) :
    Information.Sufficient possible
        (fun s (j : Job) => t.allows p (.submit [j]) ∧ j.safe post s) see ↔
      ∀ s, possible s → ∃ j : Job, ∀ live, possible live → see live = see s →
        t.allows p (.submit [j]) ∧ j.safe post live := by
  letI : Nonempty Job := ⟨⟨[],[]⟩⟩
  exact Information.sufficient_iff ..

/-- With no external mutation, even a failed or unfinished strategy
cannot write and then restore an out-of-scope file between requests. -/
theorem protectedPath (t : Task) (p : Profile) (choose : Controller)
    (s : Project) (fuel : Nat) (i : Path) (outside : i ∉ t.writable) :
    ((Strategy.mk p choose).run t {initial := s} fuel).final i = s i := by
  suffices ∀ (u : Project) (h : History),
      (loop t p choose {initial := s} fuel u h).final i = u i from this _ _
  induction fuel with
  | zero => intros; rfl
  | succ n ih =>
    intro u h
    rw [loop]
    split
    · rfl
    · next r found =>
      dsimp only
      split
      · next ha =>
        split
        · exact (ih _ _).trans (scope t p u r ha i outside)
        · rfl
      · rfl

end H32.FileChange
