import H32.FileChange.ChangeTool

/-! A project is addressed by canonical resource identities. A deleted
file retains its revision. There is no implicit directory snapshot.
All changes in one job prepare against the same input project. -/
namespace H32.FileChange

open Locator (Doc)

abbrev Path := Nat

structure Cell where
  rev : Nat
  body : Option Doc
  deriving DecidableEq, Repr

abbrev Project := Path → Cell

inductive Op where
  | modify (tool : Tool)
  | create (doc : Doc)
  | remove
  | copy (source : Path)
  deriving DecidableEq, Repr

structure Change where
  path : Path
  op : Op
  deriving DecidableEq, Repr

structure Job where
  guards : List (Path × Nat)
  changes : List Change
  deriving DecidableEq, Repr

structure Ack where
  wrote : Bool
  items : List (Path × List Bool)
  deriving DecidableEq, Repr

def Job.writes (j : Job) := j.changes.map Change.path

def Change.sources (c : Change) : List Path :=
  match c.op with
  | .copy src => [src]
  | _ => []

/-- Guards include observed inputs used to compute an edit elsewhere. -/
def Job.deps (j : Job) :=
  j.writes ++ j.guards.map Prod.fst ++ j.changes.flatMap Change.sources

theorem Job.readsWrite (j : Job) (p : Path) (h : p ∈ j.writes) : p ∈ j.deps := by
  simp [Job.deps,h]

/-- Outer none is a refusal. The inner none is a successful deletion. -/
abbrev Result := Option (Option Doc × List Bool)

def propose (c : Change) (s : Project) : Result :=
  let x := s c.path
  match c.op, x.body with
  | .modify tool, some d =>
    (tool.run ⟨x.rev,d⟩).map fun r => (some r.1,r.2)
  | .create d, none => some (some d,[])
  | .copy src, none => (s src).body.map fun d => (some d,[])
  | .remove, some _ => some (none,[])
  | _,_ => none

def Job.proposals (j : Job) (s : Project) :=
  j.changes.map fun c => (c.path, propose c s)

def Job.checks (j : Job) (s : Project) :=
  j.guards.map fun g => (s g.1).rev == g.2

/-- At most one proposal per path. Multiple sites within one file use
the local tool's own request grammar, including partial admission. -/
def Job.ready (j : Job) (s : Project) : Bool :=
  !j.changes.isEmpty && decide j.writes.Nodup &&
    (j.checks s).all id && (j.proposals s).all (fun w => w.2.isSome)

def Job.ack (j : Job) (s : Project) : Ack :=
  if j.ready s then
    ⟨true, (j.proposals s).filterMap fun w => w.2.map fun r => (w.1,r.2)⟩
  else ⟨false,[]⟩

def Job.after (j : Job) (s : Project) : Project := fun p =>
  if j.ready s then
    match (j.proposals s).find? (fun w => w.1 == p) with
    | some (_,some r) => ⟨(s p).rev+1,r.1⟩
    | _ => s p
  else s p

theorem Job.frame (j : Job) (s : Project) (p : Path) (h : p ∉ j.writes) :
    j.after s p = s p := by
  have missing : (j.proposals s).find? (fun w => w.1 == p) = none := by
    rw [List.find?_eq_none]
    rintro _ hw
    obtain ⟨c,hc,rfl⟩ := List.mem_map.mp hw
    exact fun e => h (List.mem_map.mpr ⟨c,hc,beq_iff_eq.mp e⟩)
  simp [Job.after,missing]

theorem Job.locality (j : Job) (s t : Project) (h : ∀ p ∈ j.deps, s p = t p) :
    j.ack s = j.ack t ∧ ∀ p ∈ j.writes, j.after s p = j.after t p := by
  have guards : j.checks s = j.checks t := by
    apply List.map_congr_left
    intro g hg
    have member : g.1 ∈ j.guards.map Prod.fst := List.mem_map_of_mem hg
    rw [h _ (by simp [deps,member])]
  have outputs : j.proposals s = j.proposals t := by
    apply List.map_congr_left
    intro c hc
    have here := h c.path (j.readsWrite _ (List.mem_map_of_mem hc))
    have other (k : Path) (hk : k ∈ c.sources) : s k = t k :=
      h k (List.mem_append_right _ (List.mem_flatMap.mpr ⟨c,hc,hk⟩))
    simp only [propose,here]
    cases (t c.path).body <;> cases op : c.op <;> try rfl
    next src => simp [other src (by simp [Change.sources,op])]

  have readyEq : j.ready s = j.ready t := by simp [ready,guards,outputs]
  constructor
  · simp [ack,readyEq,outputs]
  · intro p hp
    simp [after,readyEq,outputs,h _ (j.readsWrite _ hp)]

theorem Job.rejected (j : Job) (s : Project) (fail : (j.ack s).wrote = false) :
    j.after s = s := by
  funext p
  by_cases e : j.ready s <;> simp [ack,after,e] at fail ⊢

theorem Job.stale (j : Job) (s : Project) (p v : Nat) (guarded : (p,v) ∈ j.guards)
    (lost : (s p).rev ≠ v) : (j.ack s).wrote = false ∧ j.after s = s := by
  have no : (j.checks s).all id = false := by
    apply Classical.byContradiction
    intro h
    have ok := List.all_eq_true.mp (show (j.checks s).all id = true by simpa using h)
    have bad := ok ((s p).rev == v) (List.mem_map.mpr ⟨(p,v),guarded,rfl⟩)
    simp [lost] at bad
  have h : (j.ack s).wrote = false := by simp [ack,ready,no]
  exact ⟨h,j.rejected s h⟩

private theorem one_change (cs : List Change) (unique : (cs.map Change.path).Nodup)
    {c d : Change} (hc : c ∈ cs) (hd : d ∈ cs) (same : d.path = c.path) : d = c := by
  induction cs with
  | nil => contradiction
  | cons x xs ih =>
    obtain ⟨fresh,tail⟩ := List.nodup_cons.mp unique
    rcases List.mem_cons.mp hc with rfl|mc <;> rcases List.mem_cons.mp hd with rfl|md
    · rfl
    · exact (fresh (List.mem_map.mpr ⟨_,md,same⟩)).elim
    · exact (fresh (List.mem_map.mpr ⟨_,mc,same.symm⟩)).elim
    · exact ih tail mc md

/-- Every announced path has one proposal. Its body (including a
tombstone), next revision and per-item receipt belong to that proposal. -/
theorem Job.commitAt (j : Job) (s : Project) (p : Path)
    (ok : j.ready s) (written : p ∈ j.writes) :
    ∃ c ∈ j.changes, c.path = p ∧ (∀ d ∈ j.changes, d.path = p → d = c) ∧
      ∃ body items, propose c s = some (body,items) ∧
        j.after s p = ⟨(s p).rev + 1,body⟩ ∧ (p,items) ∈ (j.ack s).items := by
  obtain ⟨c,hc,rfl⟩ := List.mem_map.mp written
  have prep := ok
  simp only [ready,Bool.and_eq_true,decide_eq_true_eq,List.all_eq_true] at prep
  have one := fun d hd e => one_change j.changes prep.1.1.2 hc (d := d) hd e
  have mem : (c.path, propose c s) ∈ j.proposals s := List.mem_map.mpr ⟨c,hc,rfl⟩
  obtain ⟨⟨body,items⟩,issued⟩ := Option.isSome_iff_exists.mp (prep.2 _ mem)
  change propose c s = some (body,items) at issued
  have found : (j.proposals s).find? (fun w => w.1 == c.path) =
      some (c.path, some (body,items)) := by
    cases eq : (j.proposals s).find? (fun w => w.1 == c.path) with
    | none => exact ((List.find?_eq_none.mp eq _ mem) (by simp)).elim
    | some pair =>
      obtain ⟨d,hd,rfl⟩ := List.mem_map.mp (List.mem_of_find?_eq_some eq)
      have hit := List.find?_some eq
      have same := one d hd (beq_iff_eq.mp hit)
      rw [same,issued]
  refine ⟨c,hc,rfl,one,body,items,issued,?_,?_⟩
  · simp [after,ok,found]
  · rw [ack,if_pos ok]
    exact List.mem_filterMap.mpr ⟨_,mem,by simp [issued]⟩

theorem Job.revision (j : Job) (s : Project) (p : Path)
    (ok : j.ready s) (written : p ∈ j.writes) :
    (j.after s p).rev = (s p).rev + 1 := by
  obtain ⟨_,_,_,_,_,_,_,h,_⟩ := j.commitAt s p ok written
  rw [h]

/-- Delete and recreate identical content. An unguarded removal still
succeeds, while an original revision guard refuses the stale request. -/
theorem Job.aba :
    let initial : Project := fun p => ⟨5,if p = 0 then some [7] else none⟩
    let remove : Job := ⟨[],[⟨0,.remove⟩]⟩
    let create : Job := ⟨[],[⟨0,.create [7]⟩]⟩
    let check : Job := ⟨[(0,5)],remove.changes⟩
    let deleted := remove.after initial
    let restored := create.after deleted
    deleted 0 = ⟨6,none⟩ ∧ restored 0 = ⟨7,(initial 0).body⟩ ∧
      (check.ack initial).wrote ∧ (remove.ack restored).wrote ∧
      (check.ack restored).wrote = false ∧ check.after restored = restored := by
  refine ⟨by decide,by decide,by decide,by decide,?_⟩
  exact Job.stale _ _ 0 5 (by decide) (by decide)

end H32.FileChange
