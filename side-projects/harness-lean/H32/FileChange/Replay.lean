import H32.FileChange

/-! Replay needs the initial bodies and revisions in the admitted read set.
No knowledge of unrelated paths or of the private audit frames is required. -/
namespace H32.FileChange.Replay

def Agree (t : Task) (s u : Project) := ∀ i ∈ t.readable, s i = u i

variable {t : Task} {s u : Project}

private theorem wave (js : List Job) (same : Agree t s u)
    (deps : ∀ j ∈ js, ∀ i ∈ j.deps, i ∈ t.readable) :
    Parallel.reported s js = Parallel.reported u js ∧
    Agree t (Parallel.finish s js) (Parallel.finish u js) := by
  induction js generalizing s u with
  | nil => exact ⟨rfl,same⟩
  | cons j js ih =>
    obtain ⟨ack,written⟩ := j.locality s u (fun i h => same i (deps j (by simp) i h))
    have step : Agree t (j.after s) (j.after u) := by
      intro i hi
      by_cases w : i ∈ j.writes
      · exact written i w
      · rw [j.frame _ i w,j.frame _ i w,same i hi]
    obtain ⟨rest,final⟩ := ih step (fun k hk => deps k (by simp [hk]))
    exact ⟨by rw [Parallel.reported,Parallel.reported,ack,rest],final⟩

/-- Every admitted request depends only on the readable projection, including
the source paths of copies, all version guards and all tests in Verify. -/
theorem step {p : Profile} {r : Request} (ok : t.allows p r) (same : Agree t s u) :
    Request.answer s r = Request.answer u r ∧
    Agree t (Request.effect s r) (Request.effect u r) := by
  cases r with
  | read qs =>
    simp only [Task.allows,Bool.and_eq_true,List.all_eq_true,List.contains_iff_mem] at ok
    refine ⟨congrArg Answer.read (List.map_congr_left ?_),same⟩
    intro q hq
    simp only [Query.observe,same q.path (ok.2 q hq).1]
  | verify ts =>
    simp only [Task.allows,Bool.and_eq_true,List.all_eq_true,List.contains_iff_mem] at ok
    have eq (a : Test) (ha : a ∈ ts) : Test.holds s a = Test.holds u a := by
      have key (i : Path) (hi : i ∈ a.paths) :=
        same i (ok.2 i (List.mem_flatMap.mpr ⟨a,ha,hi⟩))
      cases a with
      | same i j => simp only [Test.holds,key i (by simp [Test.paths]),key j (by simp [Test.paths])]
      | body i _ | version i _ => simp only [Test.holds,key i (by simp [Test.paths])]
    refine ⟨congrArg Answer.verify ?_,same⟩
    rw [Bool.eq_iff_iff,List.all_eq_true,List.all_eq_true]
    exact ⟨fun h a ha => (eq a ha) ▸ h a ha,fun h a ha => (eq a ha).symm ▸ h a ha⟩
  | submit js =>
    simp only [Task.allows,Bool.and_eq_true,List.all_eq_true,List.contains_iff_mem] at ok
    obtain ⟨acks,final⟩ := wave js same (fun j hj => (ok.2 j hj).1.1)
    exact ⟨by simp only [Request.answer,acks],final⟩

/-- Reapply each recorded request to a local model. A refused operation
has no effect. Partial batches deterministically reproduce their bitmap. -/
def replay (initial : Project) (history : History) :=
  history.foldl (fun x e => Request.effect x e.1) initial

private theorem coupled (a : Strategy) (x y : Project) (n : Nat)
    (h : History) (same : Agree t s u) :
    let left := loop t a.tools a.choose {initial := x} n s h
    let right := loop t a.tools a.choose {initial := y} n u h
    left.frames.map Frame.exchange = right.frames.map Frame.exchange ∧
    left.stop = right.stop ∧ Agree t left.final right.final ∧
    replay u (left.frames.map Frame.exchange) = right.final := by
  induction n generalizing s u h with
  | zero => exact ⟨rfl,rfl,same,rfl⟩
  | succ n ih =>
    have valid (z : Project) : t.validStep z z := by simp [Task.validStep]
    cases choice : a.choose h with
    | none => simp only [loop,choice,true_and]; exact ⟨same,rfl⟩
    | some r =>
      by_cases ok : t.allows a.tools r
      · obtain ⟨ans,after⟩ := step ok same
        have next := ih (h ++ [(r,Request.answer u r)]) after
        simp only [loop,choice,ok,if_true,valid,Frame.after,Frame.exchange,
          List.map_cons,ans,List.cons.injEq,true_and]
        exact next
      · simp only [loop,choice,if_neg ok,true_and]; exact ⟨same,rfl⟩

/-- For an arbitrary finite run without external intervention, changing
unreadable files cannot affect the visible exchanges or the stop reason.
Replaying those exchanges from any completion of the initial view recovers
the final readable state. No success or completion assumption is needed. -/
theorem reconstruct (a : Strategy) (n : Nat) (same : Agree t s u) :
    let left := a.run t {initial := s} n
    let right := a.run t {initial := u} n
    left.frames.map Frame.exchange = right.frames.map Frame.exchange ∧
    left.stop = right.stop ∧ Agree t left.final right.final ∧
    Agree t left.final (replay u (left.frames.map Frame.exchange)) := by
  obtain ⟨events,stop,final,eq⟩ := coupled a s u n [] same
  exact ⟨events,stop,final,eq.symm ▸ final⟩

end H32.FileChange.Replay
