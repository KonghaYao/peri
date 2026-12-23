import H32.FileChange.Project

/-! Read replies are indexed by the caller's retained query. Each
revision belongs to one file. The same revision in two possible worlds
does not encode a particular body. Row tags follow Edit's ideal model. -/
namespace H32.FileChange

open Locator (Doc)

namespace Information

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

end Information

inductive ReadMode where
  | meta
  | whole
  | window (start count : Nat)
  | matches (old : Doc)
  | tags (offsets : List Nat)
  deriving DecidableEq, Repr

structure Query where
  path : Path
  mode : ReadMode
  deriving DecidableEq, Repr

inductive ReadResult where
  | missing
  | meta (length : Nat)
  | whole (doc : Doc)
  | window (start : Nat) (rows : Doc)
  | matches (offsets : List Nat)
  | tags (rows : List (Nat × Option Nat))
  deriving DecidableEq, Repr

structure Evidence where
  rev : Nat
  result : ReadResult
  deriving DecidableEq, Repr

def ReadMode.inspect (d : Doc) : ReadMode → ReadResult
  | .meta => .meta d.length
  | .whole => .whole d
  | .window i n => .window i ((d.drop i).take n)
  | .matches old => .matches (BatchResolve.hits d old)
  | .tags xs => .tags (xs.map fun i => (i,d[i]?))

def Query.observe (q : Query) (s : Project) : Evidence :=
  let c := s q.path
  ⟨c.rev, match c.body with
          | none => .missing
          | some d => q.mode.inspect d⟩

/-- The whole list is observed on one project. Reads separated by a
publication must retain their own projects and revisions. -/
def observeAll (qs : List Query) (s : Project) := qs.map (fun q => q.observe s)

theorem Query.whole_iff (p : Path) (s t : Project) :
    Query.observe ⟨p,.whole⟩ s = Query.observe ⟨p,.whole⟩ t ↔ s p = t p := by
  simp only [Query.observe]
  cases s p with
  | mk a d =>
    cases t p with
    | mk b e => cases d <;> cases e <;> simp [ReadMode.inspect]

theorem Query.distinguish (q : Query) (s t : Project)
    (gone : (s q.path).body = none) (here : (t q.path).body = some []) :
    q.observe s ≠ q.observe t := by
  simp only [Query.observe, gone, here]
  cases q.mode <;> simp [ReadMode.inspect]

theorem Query.matches_iff (d old : Doc) (i : Nat) :
    ReadMode.inspect d (.matches old) = .matches [i] ↔
      (d.drop i).take old.length = old ∧ BatchResolve.Unique d old := by
  simp [ReadMode.inspect,BatchResolve.singleton_iff]

theorem Query.frame (q : Query) (j : Job) (s : Project) (h : q.path ∉ j.writes) :
    q.observe (j.after s) = q.observe s := by simp [observe,j.frame s _ h]

theorem Query.changed (q : Query) (j : Job) (s : Project)
    (ok : j.ready s) (h : q.path ∈ j.writes) :
    (q.observe (j.after s)).rev = (q.observe s).rev + 1 :=
  j.revision s q.path ok h

/-- Publication and the task's pre/post relation must both hold. -/
def Job.safe (j : Job) (post : Project → Project → Prop) (s : Project) :=
  j.ready s = true ∧ post s (j.after s)

variable {V U : Type} (possible : Project → Prop) (post : Project → Project → Prop)

def CanAct (see : Project → V) :=
  Information.Sufficient possible (fun s (j : Job) => j.safe post s) see

def Common (s t : Project) := ∃ j : Job, j.safe post s ∧ j.safe post t

local instance : Nonempty Job := ⟨⟨[],[]⟩⟩

theorem canAct_iff (see : Project → V) :
    CanAct possible post see ↔
      ∀ s, possible s → ∃ j : Job, ∀ t, possible t → see t = see s → j.safe post t :=
  Information.sufficient_iff ..

theorem refine_observation (see : Project → V) (more : Project → U)
    (finer : ∀ s, possible s → ∀ t, possible t → more t = more s → see t = see s)
    (ok : CanAct possible post see) : CanAct possible post more :=
  Information.refine_view _ _ _ _ finer ok

/-- Read refinement on the same live project, with no intervening write. -/
theorem append_enough (qs more : List Query)
    (ok : CanAct possible post (observeAll qs)) :
    CanAct possible post (observeAll (qs ++ more)) := by
  apply refine_observation _ _ _ _ _ ok
  intro s _ t _ eq
  have same := congrArg (List.take qs.length) eq
  simpa [observeAll] using same

theorem whole_enough (q : Query) (ok : CanAct possible post q.observe) :
    CanAct possible post (Query.observe ⟨q.path,.whole⟩) := by
  apply refine_observation _ _ _ _ _ ok
  intro s _ t _ eq
  simp only [Query.observe,(Query.whole_iff ..).mp eq]

/-- For two possible states the common-job condition is sufficient and
necessary if their views coincide. For larger sets, use the full class. -/
theorem pair_iff (see : Project → V) (s t : Project) (same : see s = see t) :
    CanAct (fun u => u = s ∨ u = t) post see ↔ Common post s t := by
  constructor
  · intro h
    obtain ⟨j,ok⟩ := (canAct_iff ..).mp h s (Or.inl rfl)
    exact ⟨j,ok s (Or.inl rfl) rfl,ok t (Or.inr rfl) same.symm⟩
  · rintro ⟨j,a,b⟩
    exact ⟨fun _ => j,fun u hu => by rcases hu with rfl|rfl <;> assumption⟩

/-- Under this grammar a copy can target only a missing file. For an
existing destination, another file may block publication via a guard
but cannot change what the same accepted job writes there. -/
theorem Job.same_existing (j : Job) (p : Path) (s t : Project)
    (existsHere : (s p).body ≠ none) (same : s p = t p)
    (a : j.ready s) (b : j.ready t) : j.after s p = j.after t p := by
  by_cases w : p ∈ j.writes
  · obtain ⟨c,hc,cp,uniq,body,bits,pr,atS,_⟩ := j.commitAt s p a w
    obtain ⟨d,hd,dp,_,_,_,pr',atT,_⟩ := j.commitAt t p b w
    have dc := uniq d hd dp
    subst d
    have localEq : propose c s = propose c t := by
      simp only [propose,cp,← same]
      cases h : (s p).body with
      | none => contradiction
      | some _ => cases c.op <;> rfl
    rw [localEq,pr'] at pr
    simp only [Option.some.injEq,Prod.mk.injEq] at pr
    rw [atS,atT,same,pr.1]
  · rw [j.frame s p w,j.frame t p w,same]

namespace Transfer

/-- Read the second row of file 0 and write it to file 1. -/
def state (a : Nat) : Project := fun p =>
  ⟨0, if p = 0 then some [7,a] else if p = 1 then some [0] else none⟩

def worlds (s : Project) := s = state 2 ∨ s = state 3

def target (s t : Project) :=
  (t 1).body = (s 0).body.map (List.drop 1) ∧ ∀ p, p ≠ 1 → t p = s p

def write (v : Nat) : Job :=
  ⟨[(0,0),(1,0)],[⟨1,.modify (.literal [0] [v] false)⟩]⟩

theorem possibleAt (a : Nat) : (write a).safe target (state a) := by
  refine ⟨?_,?_,fun p h => (write a).frame _ p (by simp [write,Job.writes,h])⟩
  · rfl
  · rfl

theorem conflict : ¬ Common target (state 2) (state 3) := by
  rintro ⟨j,⟨a,x,_⟩,⟨b,y,_⟩⟩
  have eq := j.same_existing 1 (state 2) (state 3) (by decide) rfl a b
  rw [eq,y] at x
  contradiction

theorem enough (q : Query) (diff : q.observe (state 2) ≠ q.observe (state 3)) :
    CanAct worlds target q.observe := by
  refine ⟨fun e => if e = q.observe (state 2) then write 2 else write 3,?_⟩
  rintro _ (rfl|rfl)
  · simpa using possibleAt 2
  · simpa [Ne.symm diff] using possibleAt 3

/-- Same revision, same length and same first row. The missing evidence
can be bought with a second-row window or a search under this prior. -/
theorem strict :
    ¬ CanAct worlds target (Query.observe ⟨0,.window 0 1⟩) ∧
    ¬ CanAct worlds target (Query.observe ⟨0,.meta⟩) ∧
    CanAct worlds target (Query.observe ⟨0,.window 1 1⟩) ∧
    CanAct worlds target (Query.observe ⟨0,.matches [3]⟩) ∧
    CanAct worlds target (Query.observe ⟨0,.whole⟩) := by
  refine ⟨?_,?_,enough _ (by decide), enough _ (by decide),enough _ (by decide)⟩
  · exact fun h => conflict ((pair_iff target (Query.observe ⟨0,.window 0 1⟩) (state 2) (state 3) rfl).mp h)
  · exact fun h => conflict ((pair_iff target (Query.observe ⟨0,.meta⟩) (state 2) (state 3) rfl).mp h)

end Transfer
end H32.FileChange
