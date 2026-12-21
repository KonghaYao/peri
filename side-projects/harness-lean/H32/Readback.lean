import Init

/-! Compare explicit reads between acknowledged writes with a local updated
view. Rows denote complete line contents. All successful splices here are
at known positions. Search, conflict detection and I/O are separate layers. -/
namespace H32.Readback

abbrev Rows := List Nat

structure Edit where
  pos : Nat
  remove : Nat
  put : Rows
  deriving DecidableEq, Repr

/-- A request may depend on the latest view, even on newly inserted rows. -/
abbrev Plan := Rows → Edit

def splice (xs : Rows) (base : Nat) (e : Edit) : Rows :=
  xs.take (base + e.pos) ++ e.put ++ xs.drop (base + e.pos + e.remove)

def read (xs : Rows) (base width : Nat) : Rows :=
  (xs.drop base).take width

theorem frame (p v s : Rows) (e : Edit) (fits : e.pos + e.remove ≤ v.length) :
    splice (p ++ v ++ s) p.length e = p ++ splice v 0 e ++ s := by
  have pos : e.pos ≤ v.length := by omega
  unfold splice
  rw [List.append_assoc p v s, Nat.add_assoc p.length, List.take_append, List.drop_append,
    List.take_append_of_le_length pos, List.drop_append_of_le_length fits]
  simp [List.append_assoc]

theorem window (p v s : Rows) : read (p ++ v ++ s) p.length v.length = v := by
  simp [read, List.append_assoc]

def Fits (v : Rows) : List Plan → Prop
  | [] => True
  | f :: fs => (f v).pos + (f v).remove ≤ v.length ∧ Fits (splice v 0 (f v)) fs

structure Trace where
  writes : List Edit
  file : Rows
  reads : List Rows
  deriving DecidableEq, Repr

/-- The first view is already available. Charge only the extra reads between
writes. A read observes the actual file. A local update uses just the request
and the preceding window. The server always splices the whole file. -/
def run (again : Bool) (base : Nat) (file view : Rows) : List Plan → Trace
  | [] => ⟨[], file, []⟩
  | f :: fs =>
    let e := f view
    let post := splice file base e
    let predicted := splice view 0 e
    let obs := if again && !fs.isEmpty then [read post base predicted.length] else []
    let t := run again base post (obs.headD predicted) fs
    ⟨e :: t.writes, t.file, obs ++ t.reads⟩

/-- Windows strictly between consecutive writes. -/
def between (view : Rows) : List Plan → List Rows
  | [] => []
  | f :: fs =>
    let next := splice view 0 (f view)
    (if fs.isEmpty then [] else [next]) ++ between next fs

theorem no_read (base : Nat) (file view : Rows) (fs : List Plan) :
    (run false base file view fs).reads = [] := by
  induction fs generalizing file view with
  | nil => rfl
  | cons f fs ih => simp [run, ih]

/-- Equality includes *all* adaptive requests and the resulting whole file. -/
theorem equivalent (p v s : Rows) (fs : List Plan) (ok : Fits v fs) :
    run true p.length (p ++ v ++ s) v fs =
      { run false p.length (p ++ v ++ s) v fs with reads := between v fs } := by
  induction fs generalizing v with
  | nil => rfl
  | cons f fs ih =>
    unfold Fits at ok
    have rec := ih _ ok.2
    simp only [List.append_assoc] at rec
    rw [run, run, between, frame p v s _ ok.1, window]
    cases h : fs.isEmpty <;> simp [h, rec]

theorem count (v : Rows) (fs : List Plan) :
    (between v fs).length = fs.length - 1 := by
  induction fs generalizing v with
  | nil => rfl
  | cons f fs ih =>
    rw [between]
    simp only [List.length_append, List.length_cons, ih]
    cases fs <;> simp <;> omega

theorem savings (p v s : Rows) (fs : List Plan) (ok : Fits v fs) (many : 2 ≤ fs.length) :
    (run false p.length (p ++ v ++ s) v fs).reads.length = 0 ∧
    (run true p.length (p ++ v ++ s) v fs).reads.length = fs.length - 1 ∧
    0 < fs.length - 1 := by
  rw [no_read, equivalent p v s fs ok]
  exact ⟨rfl, count v fs, by omega⟩

/-- A non-vacuous write, read, dependent write. The second replacement text
is computed from the new second row in the enlarged window. -/
theorem dependent :
    let fs : List Plan := [fun _ => ⟨0,1,[7,9]⟩, fun v => ⟨1,1,[(v[1]?.getD 0)+1]⟩]
    Fits [4] fs ∧
      run true 1 [3,4,5] [4] fs =
        ⟨[⟨0,1,[7,9]⟩,⟨1,1,[10]⟩], [3,7,10,5], [[7,9]]⟩ ∧
      run false 1 [3,4,5] [4] fs =
        ⟨[⟨0,1,[7,9]⟩,⟨1,1,[10]⟩], [3,7,10,5], []⟩ := by
  exact ⟨⟨by decide, by decide, trivial⟩, rfl, rfl⟩

/-- A variable-window cost bound. 'measure' may include response framing,
provided each measured read costs at least floor units. -/
theorem volume (measure : Rows → Nat) (floor : Nat) (v : Rows) (fs : List Plan)
    (minimum : ∀ w ∈ between v fs, floor ≤ measure w) :
    (fs.length - 1) * floor ≤ ((between v fs).map measure).sum := by
  rw [← count v fs]
  generalize between v fs = windows at *
  induction windows with
  | nil => simp
  | cons w ws ih =>
    have head := minimum w (by simp)
    have tail := ih (fun j h => minimum j (by simp [h]))
    rw [List.length_cons, Nat.succ_mul, List.map_cons, List.sum_cons]
    omega

/-- Uniformly correct decisions require distinguishing states whose next
requests differ, even when both states have the same successful write reply. -/
theorem insufficient {State Obs Action : Type} (observe : State → Obs) (need : State → Action)
    {a b : State} (same : observe a = observe b) (different : need a ≠ need b) :
    ¬ ∃ choose : Obs → Action, ∀ state, choose (observe state) = need state := by
  rintro ⟨choose, correct⟩
  exact different ((correct a).symm.trans ((congrArg choose same).trans (correct b)))

/-- Start with [3,4,5]. A successful write produces [3,7,5]. A formatter
could have changed row 7 to 9 without changing the line count. The next
request must insert the *observed* value plus one. -/
theorem hidden_format :
    let post := splice [3,4,5] 1 ⟨0,1,[7]⟩
    let fmt := splice post 1 ⟨0,1,[9]⟩
    let need := fun file : Rows => Edit.mk 1 1 [(file[1]?.getD 0)+1]
    post.length = fmt.length ∧ need post ≠ need fmt ∧
    ¬ ∃ choose : Nat → Edit, ∀ file ∈ [post, fmt], choose file.length = need file := by
  intro post fmt need
  have diff : need post ≠ need fmt := by decide
  refine ⟨rfl, diff, ?_⟩
  rintro ⟨c, h⟩
  exact diff ((h post (by simp)).symm.trans (h fmt (by simp)))

/-- At each gap the next write must reproduce an independent bit. The policy
may choose whether to observe it based on all previous bits. A fresh receipt,
a query, or a discriminating failure can all count as an observation. -/
def Correct (ask : List Bool → Bool) (predict : List Bool → Option Bool → Bool) : Prop :=
  ∀ past bit, predict past (if ask past then some bit else none) = bit

def observations (ask : List Bool → Bool) (past : List Bool) : List Bool → Nat
  | [] => 0
  | bit :: rest => (ask past).toNat + observations ask (bit :: past) rest

theorem required {ask : List Bool → Bool} {predict : List Bool → Option Bool → Bool}
    (ok : Correct ask predict) (past : List Bool) : ask past = true := by
  cases h : ask past with
  | true => rfl
  | false =>
    have a := ok past true
    have b := ok past false
    simp only [h, Bool.false_eq_true, if_false] at a b
    exact Bool.noConfusion (a.symm.trans b)

theorem lower_bound {ask : List Bool → Bool} {predict : List Bool → Option Bool → Bool}
    (ok : Correct ask predict) (past hidden : List Bool) :
    observations ask past hidden = hidden.length := by
  induction hidden generalizing past with
  | nil => rfl
  | cons bit rest ih => simp [observations, required ok, ih, Nat.add_comm]

theorem attainable : Correct (fun _ => true) (fun _ obs => obs.getD false) := by
  intro _ _
  rfl

structure Snapshot where
  rev : Nat
  rows : Rows
  deriving DecidableEq

def applyEdit (s : Snapshot) (e : Edit) : Snapshot :=
  ⟨s.rev + 1, splice s.rows 0 e⟩

/-- Version equality is checked in the same serial step as the write. -/
def commit (expected : Nat) (s : Snapshot) (e : Edit) : Option Snapshot :=
  if expected = s.rev then some (applyEdit s e) else none

theorem revision (s : Snapshot) (es : List Edit) :
    (es.foldl applyEdit s).rev = s.rev + es.length := by
  induction es generalizing s with
  | nil => rfl
  | cons e es ih =>
    rw [List.foldl_cons, ih, List.length_cons]
    unfold applyEdit
    simp only
    omega

theorem guarded (s : Snapshot) (es : List Edit) (e : Edit) :
    commit s.rev (es.foldl applyEdit s) e =
      if es.isEmpty then some (applyEdit s e) else none := by
  simp only [commit, revision]
  cases es <;> simp

/-- After a fresh read but before commit, a second writer inserts a line
equal to the target. The positional content guard still agrees; a stable
object identity would not. -/
theorem duplicate_race :
    let seen : Snapshot := ⟨5,[3,7,5]⟩
    let late := applyEdit seen ⟨1,0,[7]⟩
    let stale : Edit := ⟨1,1,[8]⟩
    let moved : Edit := ⟨2,1,[8]⟩
    read seen.rows 1 1 = read late.rows 1 1 ∧
    (applyEdit late stale).rows = [3,8,7,5] ∧
    (applyEdit late moved).rows = [3,7,8,5] ∧
    commit seen.rev late stale = none ∧ commit late.rev late moved = some (applyEdit late moved) := by
  decide

/-- At one gap a trustworthy revision is supplied. 'project' must locate
the desired view in the *current* snapshot, including any necessary rebase.
No claim that such a locator always exists. The fallback read and revision
are sampled consistently. -/
def select (project : Rows → Rows) (old current : Snapshot) : Rows × Nat :=
  if old.rev = current.rev then (project old.rows, 0) else (project current.rows, 1)

theorem refresh (project : Rows → Rows) (s : Snapshot) (es : List Edit) :
    let current := es.foldl applyEdit s
    select project s current =
      (project current.rows, if es.isEmpty then 0 else 1) := by
  simp only [select, revision]
  cases es <;> simp

/-- Count optional content reads, excluding revision checks. Every pair gives
the acknowledged state at the beginning of that interval and its intervening
changes. No independence or distribution assumptions. -/
theorem sparse (project : Rows → Rows) (gaps : List (Snapshot × List Edit)) :
    (gaps.map (fun g => (select project g.1 (g.2.foldl applyEdit g.1)).2)).sum =
      (gaps.filter (fun g => !g.2.isEmpty)).length := by
  induction gaps with
  | nil => rfl
  | cons g gs ih =>
    rw [List.map_cons, List.sum_cons, ih, refresh, List.filter_cons]
    cases h : g.2 <;> simp [Nat.add_comm]

end H32.Readback
