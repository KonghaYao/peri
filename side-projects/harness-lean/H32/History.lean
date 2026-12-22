import H32.Tokens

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

/-! Run the edits before assigning symbolic token counts to the resulting calls.
Only reading refreshes the observed snapshot. A rejected call leaves both copies intact. -/
namespace H32.Impact

open Locator Tokens

inductive Action where
  | makeTwin | read | bare | leftmost | precise
  deriving DecidableEq

structure State where
  file : Doc
  observed : Doc
  deriving DecidableEq

def start : State := ⟨[1,2], [1,2]⟩
def goal : Doc := [2,9]

def step (s : State) (a : Action) : Option State :=
  let d := s.file
  let write := fun i v => (put d i v).map fun x => {s with file := x}
  match a with
  | .makeTwin => write (unique d [] 1) 2
  | .read => some {s with observed := d}
  | .bare => write (unique d [] 2) 9
  | .leftmost => write (first d [] 0 2) 9
  | .precise => write (snapshot s.observed d 1) 9

abbrev Log := List (Action × Result)

def run (s : State) : List Action → State × Log
  | [] => (s, [])
  | a :: rest =>
    let next := step s a
    let kind := if next.isSome then
      (if a = .read then Result.read else Result.write) else Result.failure
    let tail := run (next.getD s) rest
    (tail.1, (a, kind) :: tail.2)

def direct := run start [.makeTwin, .read, .precise]
def recovery := run start [.makeTwin, .bare, .read, .precise]

theorem observations :
    step start .bare = some ⟨[1,9], [1,2]⟩ ∧
    step start .makeTwin = some ⟨[2,2], [1,2]⟩ ∧
    step ⟨[2,2], [1,2]⟩ .precise = none ∧
    step ⟨[2,2], [1,2]⟩ .bare = none ∧
    step ⟨[2,2], [1,2]⟩ .leftmost = some ⟨[9,2], [1,2]⟩ ∧
    [9,2] ≠ goal := by decide

/-- Even an arbitrary number of intervening reads cannot disambiguate a bare request. -/
theorem rereads (s : State) (n : Nat) :
    (run s (List.replicate n .read)).1.file = s.file := by
  induction n generalizing s with
  | zero => rfl
  | succ n ih =>
    rw [List.replicate_succ]
    exact ih {s with observed := s.file}

theorem still_ambiguous (n : Nat) :
    let s := (run start (.makeTwin :: List.replicate n .read)).1
    step s .bare = none ∧ (step s .leftmost).map State.file = some [9,2] := by
  let s := (run ⟨[2,2], [1,2]⟩ (List.replicate n .read)).1
  have hd : s.file = [2,2] := rereads _ n
  change step s .bare = none ∧ (step s .leftmost).map State.file = some [9,2]
  have hu : unique [2,2] [] 2 = none := duplicate_created.2.1
  have hf : put [2,2] (first [2,2] [] 0 2) 9 = some [9,2] := duplicate_created.2.2.1
  simp only [step, hd]
  rw [hu, hf]
  exact ⟨rfl, rfl⟩

abbrev Meter := Action → Result → Turn

def turns (m : Meter) (log : Log) := log.map fun e => m e.1 e.2

theorem same_goal :
    direct.1.file = goal ∧ recovery.1 = direct.1 ∧
    recovery.2 = [(.makeTwin, .write), (.bare, .failure), (.read, .read), (.precise, .write)] :=
  by decide

/-- Shared calls have identical payload sizes. The extra failure is followed by
a read and a successful write, with one final summary request in Tokens.input. -/
theorem comparison (p : List Turn) (m : Meter) :
    let d := p ++ turns m direct.2
    let r := p ++ turns m recovery.2
    let f := size (m .bare .failure)
    let b := fresh (p ++ [m .makeTwin .write])
    direct.1.file = goal ∧ recovery.1.file = goal ∧
    fresh r = fresh d + f ∧ input r = input d + b + 3 * f ∧
    (fresh d < fresh r ↔ 0 < f) ∧ (input d < input r ↔ 0 < b ∨ 0 < f) := by
  refine ⟨same_goal.1, same_goal.2.1 ▸ same_goal.1, ?_⟩
  let xs := p ++ [m .makeTwin .write]
  let ys := [m .read .read, m .precise .write]
  let f := m .bare .failure
  have a : fresh (xs ++ f :: ys) = fresh (xs ++ ys) + size f := by
    rw [fresh_append xs (f :: ys), fresh_append xs ys]
    simp only [fresh, List.map_cons, List.sum_cons]
    omega
  have h := Tokens.insert xs ys f
  have k : ys.length = 2 := rfl
  rw [k] at h
  simp only [xs, List.append_assoc, List.cons_append, List.nil_append] at a h
  have d : turns m direct.2 = m .makeTwin .write :: ys := rfl
  have r : turns m recovery.2 = m .makeTwin .write :: f :: ys := rfl
  rw [d, r]
  simp only [f] at a h ⊢
  exact ⟨a, h, by rw [a]; omega, by rw [h]; omega⟩

end H32.Impact

/-! Marginal cost after the same first write makes the next literal ambiguous.
The locator operates on whole rows. Token fields are an additive projection
of supplied request representations, not lengths inferred from row IDs. -/
namespace H32.Reprice

open Tokens
open Impact (State goal)

inductive Call where
  | bare | exact | patch | read | tagged
  deriving DecidableEq

/-- The first write changes only the first row. The observed base is stale. -/
def post := (Impact.run Impact.start [.makeTwin]).1

def apply (s : State) : Call → Option State
  | .bare => Impact.step s .bare
  | .read => Impact.step s .read
  | .tagged => Impact.step s .precise
  | .exact =>
    (Locator.put s.file (Locator.unique s.file [2] 2) 9).map fun d => {s with file := d}
  | .patch =>
    (Locator.put s.file (Locator.first s.file [2] 0 2) 9).map fun d => {s with file := d}

/-- Each frame contains fixed request tokens and success receipt tokens.
The reject diagnostic replaces the success receipt, never adds to it. -/
structure Fields where
  literal : Turn
  patch : Turn
  snapshot : Turn
  read : Turn
  old : Nat
  new : Nat
  context : Nat
  edges : Nat
  marks : Nat
  anchor : Nat
  labels : Nat
  ambiguous : Nat
  stale : Nat

def payload (p : Fields) : Call → Nat
  | .bare => p.old + p.new
  | .exact => (p.context + p.old) + (p.context + p.new)
  | .patch => p.marks + p.context + (p.old + p.edges) + (p.new + p.edges)
  | .read => 0
  | .tagged => p.anchor + (p.new + p.edges)

def frame (p : Fields) : Call → Turn
  | .bare | .exact => p.literal
  | .patch => p.patch
  | .read => (p.read.1, p.read.2 + p.labels)
  | .tagged => p.snapshot

/-- Only the bare request and the stale snapshot fail on the five paths below. -/
def measure (p : Fields) (a : Call) (accepted : Bool) : Turn :=
  let f := frame p a
  (f.1 + payload p a,
   if accepted then f.2 else if a = .tagged then p.stale else p.ambiguous)

def replay (p : Fields) (s : State) : List Call → State × List Turn
  | [] => (s, [])
  | a :: xs =>
    let next := apply s a
    let rest := replay p (next.getD s) xs
    (rest.1, measure p a next.isSome :: rest.2)

def trace (p : Fields) (xs : List Call) := (replay p post xs).2

theorem reached (p : Fields) :
    post.file = [2,2] ∧ apply post .bare = none ∧ apply post .tagged = none ∧
    (replay p post [.exact]).1.file = goal ∧
    (replay p post [.patch]).1.file = goal ∧
    (replay p post [.read,.tagged]).1.file = goal ∧
    (replay p post [.bare,.exact]).1.file = goal ∧
    (replay p post [.tagged,.read,.tagged]).1.file = goal := by
  exact ⟨rfl,rfl,rfl,rfl,rfl,rfl,rfl,rfl⟩

theorem paths (p : Fields) :
    trace p [.exact] = [measure p .exact true] ∧
    trace p [.patch] = [measure p .patch true] ∧
    trace p [.read,.tagged] = [measure p .read true, measure p .tagged true] ∧
    trace p [.bare,.exact] = measure p .bare false :: trace p [.exact] ∧
    trace p [.tagged,.read,.tagged] =
      measure p .tagged false :: trace p [.read,.tagged] := by
  exact ⟨rfl,rfl,rfl,rfl,rfl⟩

/-- Read and write slots are ordered. Direct literal and patch reuse knowledge
of the first write. The strict snapshot variant has not obtained a new base. -/
theorem boundaries (p : Fields) :
    (fresh (trace p [.patch]) < fresh (trace p [.exact]) ↔
      size p.patch + p.marks + 2*p.edges < size p.literal + p.context) ∧
    (fresh (trace p [.read,.tagged]) < fresh (trace p [.exact]) ↔
      size p.read + p.labels + size p.snapshot + p.anchor + p.edges <
      size p.literal + p.old + 2*p.context) ∧
    (fresh (trace p [.read,.tagged]) < fresh (trace p [.patch]) ↔
      size p.read + p.labels + size p.snapshot + p.anchor <
      size p.patch + p.marks + p.context + p.old + p.edges) := by
  obtain ⟨c,b,h,_⟩ := paths p
  rw [c,b,h]
  simp [fresh, size, measure, payload, frame]
  omega

/-- An initial rejection incurs all argument tokens and the diagnostic.
There is one remaining write for exact and a read plus a write for tagged. -/
theorem rejection (p : Fields) (prior : List Turn) :
    let fc := p.literal.1 + p.old + p.new + p.ambiguous
    let fh := p.snapshot.1 + p.anchor + p.new + p.edges + p.stale
    fresh (trace p [.bare,.exact]) = fresh (trace p [.exact]) + fc ∧
    input (prior ++ trace p [.bare,.exact]) =
      input (prior ++ trace p [.exact]) + fresh prior + 2*fc ∧
    fresh (trace p [.tagged,.read,.tagged]) = fresh (trace p [.read,.tagged]) + fh ∧
    input (prior ++ trace p [.tagged,.read,.tagged]) =
      input (prior ++ trace p [.read,.tagged]) + fresh prior + 3*fh := by
  obtain ⟨c,_,h,x,y⟩ := paths p
  rw [x,y,Tokens.insert,Tokens.insert,c,h]
  simp only [fresh, List.map_cons, List.map_nil, List.sum_cons, List.sum_nil,
    List.length_cons, List.length_nil, size, measure, payload, frame]
  simp
  omega

/-- How much successful payload can the strict snapshot path afford
after it first tries a stale tag? The retry carries the new text twice
in total. The single shared copy cancels against the exact path. -/
theorem stale_iff (p : Fields) :
    fresh (trace p [.tagged,.read,.tagged]) < fresh (trace p [.exact]) ↔
      size p.read + p.labels + size p.snapshot + p.snapshot.1 + p.stale +
      2*p.anchor + 2*p.edges + p.new < size p.literal + p.old + 2*p.context := by
  rw [(rejection p []).2.2.1, (paths p).2.2.1, (paths p).1]
  simp [fresh, size, measure, payload, frame]
  omega

/-- With identical prior history and a final summary, a fresh read
adds a history round and its content will be seen twice. -/
theorem history_iff (p : Fields) (prior : List Turn) :
    input (prior ++ trace p [.read,.tagged]) < input (prior ++ trace p [.exact]) ↔
      fresh prior + 2*(size p.read + p.labels) + size p.snapshot + p.anchor + p.edges <
        size p.literal + p.old + 2*p.context := by
  rw [Tokens.append, Tokens.append, (paths p).2.2.1, (paths p).1]
  simp [input, requests, measure, payload, frame, size]
  omega

end H32.Reprice

/-! Five concrete continuations of the same first write. The objective is
fresh tokens from now until the target file is reached. These paths need
not leave identical evidence for a further edit. -/
namespace H32.PostChoice

open Reprice Tokens

inductive Path where
  | literal | patch | refresh | retryLiteral | retrySnapshot

def calls : Path → List Call
  | .literal => [.exact]
  | .patch => [.patch]
  | .refresh => [.read, .tagged]
  | .retryLiteral => [.bare, .exact]
  | .retrySnapshot => [.tagged, .read, .tagged]

def accepted (p : Fields) (x : Path) :=
  (replay p post (calls x)).1.file = Impact.goal

def cost (p : Fields) (x : Path) := fresh (trace p (calls x))

def Optimal (p : Fields) (x : Path) :=
  accepted p x ∧ ∀ y, accepted p y → cost p x ≤ cost p y

theorem valid (p : Fields) (x : Path) : accepted p x := by
  obtain ⟨_,_,_,c,b,h,rc,rh⟩ := reached p
  cases x
  · exact c
  · exact b
  · exact h
  · exact rc
  · exact rh

def least (p : Fields) :=
  min (cost p .literal) (min (cost p .patch) (cost p .refresh))

/-- Rejections never reduce fresh cost. Their prices include the failed
request and diagnostic, with no success receipt for the failed call. -/
theorem retries (p : Fields) :
    cost p .retryLiteral = cost p .literal + (p.literal.1 + p.old + p.new + p.ambiguous) ∧
    cost p .retrySnapshot =
      cost p .refresh + (p.snapshot.1 + p.anchor + p.new + p.edges + p.stale) :=
  ⟨(rejection p []).1, (rejection p []).2.2.1⟩

theorem lower (p : Fields) (x : Path) : least p ≤ cost p x := by
  obtain ⟨rc,rh⟩ := retries p
  unfold least
  cases x <;> omega

theorem attained (p : Fields) : ∃ x, accepted p x ∧ cost p x = least p := by
  by_cases c : cost p .literal ≤ min (cost p .patch) (cost p .refresh)
  · exact ⟨.literal, valid p _, by unfold least; omega⟩
  · by_cases b : cost p .patch ≤ cost p .refresh
    · exact ⟨.patch, valid p _, by unfold least; omega⟩
    · exact ⟨.refresh, valid p _, by unfold least; omega⟩

theorem optimal_iff (p : Fields) (x : Path) : Optimal p x ↔ cost p x = least p := by
  obtain ⟨y, ok, eq⟩ := attained p
  constructor
  · intro h
    exact Nat.le_antisymm (eq ▸ h.2 y ok) (lower p x)
  · intro h
    exact ⟨valid p x, fun z _ => h.symm ▸ lower p z⟩

/-- Every direct route sends the new text once. -/
theorem minimum (p : Fields) :
    least p = p.new + min (size p.literal + p.old + 2*p.context)
      (min (size p.patch + p.marks + p.context + p.old + 2*p.edges)
        (size p.read + p.labels + size p.snapshot + p.anchor + p.edges)) := by
  obtain ⟨c,b,h,_⟩ := paths p
  simp only [least, cost, calls, c, b, h]
  simp [fresh, size, Reprice.measure, payload, frame]
  omega

/-- Weak inequalities are deliberate. All cheapest routes are retained. -/
theorem direct_iff (p : Fields) :
    (Optimal p .literal ↔
      size p.literal + p.context ≤ size p.patch + p.marks + 2*p.edges ∧
      size p.literal + p.old + 2*p.context ≤
        size p.read + p.labels + size p.snapshot + p.anchor + p.edges) ∧
    (Optimal p .patch ↔
      size p.patch + p.marks + 2*p.edges ≤ size p.literal + p.context ∧
      size p.patch + p.marks + p.context + p.old + p.edges ≤
        size p.read + p.labels + size p.snapshot + p.anchor) ∧
    (Optimal p .refresh ↔
      size p.read + p.labels + size p.snapshot + p.anchor + p.edges ≤
        size p.literal + p.old + 2*p.context ∧
      size p.read + p.labels + size p.snapshot + p.anchor ≤
        size p.patch + p.marks + p.context + p.old + p.edges) := by
  obtain ⟨c,b,h,_⟩ := paths p
  simp only [optimal_iff, minimum, cost, calls, c, b, h]
  simp [fresh, size, Reprice.measure, payload, frame]
  omega

theorem retry_iff (p : Fields) :
    (Optimal p .retryLiteral ↔ Optimal p .literal ∧
      p.literal.1 + p.old + p.new + p.ambiguous = 0) ∧
    (Optimal p .retrySnapshot ↔ Optimal p .refresh ∧
      p.snapshot.1 + p.anchor + p.new + p.edges + p.stale = 0) := by
  obtain ⟨rc,rh⟩ := retries p
  have c := lower p .literal
  have h := lower p .refresh
  simp only [optimal_iff, rc, rh]
  omega

end H32.PostChoice
