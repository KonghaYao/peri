import H32.BatchCost
import H32.History
import H32.Flow

/-! Connect exact text resolution, the single publication boundary, mandatory
observations and the field catalog. Other methods supply their own evidence.
Atom IDs and the chosen lengths of encoded fields are different quantities. -/
namespace H32.BatchExecution

open Splice BatchResolve BatchCommit Optimal Tokens

/-- Independent target specification on the original image. -/
def Target (doc : Text) (req : Request) (out : Text) : Prop :=
  req ≠ [] ∧ ∃ (ps : List Piece) (tail : Text),
    req = ps.map pair ∧ doc = render Piece.old tail ps ∧
    (∀ p ∈ ps, Unique doc p.old) ∧ out = render Piece.put tail ps

def execute (base live : Snapshot) (req : Request) : Option Snapshot :=
  Edit.execute live (.strict base req)

theorem execute_iff (base live next : Snapshot) (req : Request) :
    execute base live req = some next ↔
    live = base ∧ Target base.doc req next.doc ∧ next.rev = base.rev + 1 := by
  rw [execute, Edit.execute, publish_iff, prepare_iff]
  rfl

/-- Any cut, including a lost reply, leaves either the entire incoming
state or the complete specified output. No partially applied prefix. -/
theorem atomic (base live : Snapshot) (req : Request) (c : Cut) :
    let a : Attempt := ⟨base, prepare base.doc req, c⟩
    let after := advance live a
    (after = live ↔ c = .before ∨ live ≠ base ∨ ¬ ∃ out, Target base.doc req out) ∧
    (after ≠ live → live = base ∧ Target base.doc req after.doc ∧ after.rev = base.rev+1) := by
  intro a after
  have miss : prepare base.doc req = none ↔ ¬ ∃ out, Target base.doc req out := by
    unfold Target
    simp only [← prepare_iff]
    cases prepare base.doc req <;> simp
  constructor
  · rw [← miss]
    exact unchanged_iff live a
  · intro changed
    obtain same | ⟨hb, hp, hr⟩ := old_or_new live a
    · exact (changed same).elim
    · exact ⟨hb, (prepare_iff ..).mp hp, hr.trans (congrArg (·.rev + 1) hb)⟩

/-- The actual publication supplies the observed file. The field encoder
must charge for exactly the number of pairs supplied to the resolver. -/
def evidence (b : Batch) (base live : Snapshot) (req : Request)
    (other : Method → Option Images) : Method → Option Images
  | .batchExact =>
      if req.length = b.extraSites+1 then
        (execute base live req).map fun s => [s.doc]
      else none
  | m => other m

theorem observed_iff (b : Batch) (base live : Snapshot) (req : Request)
    (other : Method → Option Images) (goal : Images) :
    evidence b base live req other .batchExact = some goal ↔
      req.length = b.extraSites+1 ∧ live = base ∧
        ∃ out, Target base.doc req out ∧ goal = [out] := by
  simp only [evidence]
  split
  · next len =>
    constructor
    · intro h
      obtain ⟨s, hs, rfl⟩ := Option.map_eq_some.mp h
      obtain ⟨hb,t,_⟩ := (execute_iff ..).mp hs
      exact ⟨len, hb, s.doc, t, rfl⟩
    · rintro ⟨_,hb,out,t,rfl⟩
      exact Option.map_eq_some.mpr ⟨⟨base.rev+1, out⟩,(execute_iff ..).mpr ⟨hb,t,rfl⟩,rfl⟩
  · next len => simp [len]

/-- One publication can compete only for a single required observation.
Field lengths, permissions and competitor behavior remain conditional. -/
theorem selected_iff (b : Batch) (base live : Snapshot) (req : Request)
    (other : Method → Option Images) (goal : Images) :
    let out := evidence b base live req other
    Method.batchExact ∈ best fresh goal (candidates b out) ↔
      (req.length = b.extraSites+1 ∧ live = base ∧
        ∃ image, Target base.doc req image ∧ goal = [image]) ∧
      ∀ m, (trial b out m).observed = some goal → BatchFields.left b m ≤ BatchFields.right b m := by
  intro out
  rw [BatchFields.winner_iff, observed_iff]

theorem intermediate (b : Batch) (base live : Snapshot) (req : Request)
    (other : Method → Option Images) (x y : Text) (rest : Images) :
    Method.batchExact ∉ best fresh (x::y::rest) (candidates b (evidence b base live req other)) := by
  intro h
  obtain ⟨_, _, _, _, impossible⟩ := ((selected_iff ..).mp h).1
  simp at impossible

/-- Each required observation ends a batch. A policy is free to choose the
next request from the newly observed revision, even for a new target. -/
abbrev Policy := Snapshot → Request

def observe (s : Snapshot) : List Policy → Option Images
  | [] => some []
  | f :: fs => (execute s s (f s)).bind fun t =>
      (observe t fs).map fun images => t.doc :: images

def Conforms (s : Snapshot) : List Policy → Images → Prop
  | [], g => g = []
  | _ :: _, [] => False
  | f :: fs, d :: ds =>
      Target s.doc (f s) d ∧ Conforms ⟨s.rev + 1, d⟩ fs ds

/-- No interference during or between these successful rounds. Every
observation is specified by a new partition of the corresponding version. -/
theorem readback_iff (s : Snapshot) (fs : List Policy) (goal : Images) :
    observe s fs = some goal ↔ Conforms s fs goal := by
  induction fs generalizing s goal with
  | nil => simp [observe, Conforms, eq_comm]
  | cons f fs ih =>
    rw [observe, Option.bind_eq_some]
    constructor
    · rintro ⟨⟨rev,doc⟩, eff, mapped⟩
      obtain ⟨_, target, e⟩ := (execute_iff ..).mp eff
      obtain ⟨images, obs, eq⟩ := Option.map_eq_some.mp mapped
      subst goal
      change rev = s.rev+1 at e
      subst rev
      exact ⟨target, (ih _ _).mp obs⟩
    · cases goal with
      | nil => simp [Conforms]
      | cons d ds =>
        rw [Conforms]
        rintro ⟨t, rest⟩
        exact ⟨⟨s.rev+1,d⟩, (execute_iff ..).mpr ⟨rfl,t,rfl⟩,
          Option.map_eq_some.mpr ⟨ds, (ih _ _).mpr rest,rfl⟩⟩

/-- Same terminal image. The single publish cannot reveal the middle file.
Peri's second bare edit fails; a successful first edit is not rolled back. -/
theorem twins :
    let s : Snapshot := ⟨0,[1,2]⟩
    let req : Request := [([1],[2]), ([2],[9])]
    let old := Peri.run s.doc [.write [1] [2] false, .write [2] [9] false]
    observe s [fun _ => req] = some [[2,9]] ∧
    observe s [fun _ => [([1],[2])], fun _ => [([2],[9])]] = none ∧
    observe s [fun _ => [([1],[2])], fun t => [(t.doc,[2,9])]] =
      some [[2,2],[2,9]] ∧ old.commits = 1 ∧ old.file = [2,2] := by
  intro s req old
  refine ⟨by decide, by decide, by decide, ?_⟩
  simp [old, s, Peri.run, Peri.edit, Peri.scan]

/-- Both paths can report success and still disagree. After a→b,
the serial non-overlapping scan of bbb picks the first bb. -/
theorem both_commit_different :
    let doc := [97, 98, 98]
    let base : Snapshot := ⟨0, doc⟩
    let old := Peri.run doc [.write [97] [98] false, .write [98, 98] [97] false]
    execute base base [([97], [98]), ([98, 98], [97])] = some ⟨1, [98, 97]⟩ ∧
      old.commits = 2 ∧ old.file = [97, 98] := by
  intro doc base old
  constructor
  · decide
  · simp [old, doc, Peri.run, Peri.edit, Peri.scan]

/-- Extra context is itself part of the checked interval. -/
theorem context_overlap :
    let s : Snapshot := ⟨0,[1,1]⟩
    execute s s [([1,1],[2,1]),([1,1],[1,3])] = none ∧
    execute s s [([1,1],[2,3])] = some ⟨1,[2,3]⟩ := by decide

/-- A successful batch can restore the same image even when every item
changes its own fragment. Its revision must still advance. -/
theorem unchanged_body :
    let s : Snapshot := ⟨0,[1,2]⟩
    let req : Request := [([1],[1,2]),([2],[])]
    execute s s req = some ⟨1,s.doc⟩ ∧ execute s ⟨1,s.doc⟩ req = none := by decide

/-- Rebasing an old instruction is a new operation. Its unique literal
may have moved, or a lost success may be repeated under a new revision. -/
theorem refresh_risk :
    let s : Snapshot := ⟨0,[1,2]⟩
    let t : Snapshot := ⟨1,[2,3]⟩
    let q : Request := [([2],[9])]
    let twice : Request := [([1],[1,3])]
    execute s s [([1],[2]),([2],[3])] = some t ∧
    execute s t q = none ∧ execute t t q = some ⟨2,[9,3]⟩ ∧
    observe s [fun _ => twice, fun _ => twice] = some [[1,3,2],[1,3,3,2]] := by decide

end H32.BatchExecution

/-! Small executable cross-protocol witnesses. Atoms are complete rows
(or single literal nodes for a global rule). Use exact matching only,
fresh addresses and no formatter. No claim about parser or transport.
Each projection specifies a particular request, not all encodings. -/
namespace H32.BatchCases

open Optimal Locator BatchExecution

structure Site where
  i : Nat
  old : Nat
  new : Nat
  ctx : Doc

def Site.pair (s : Site) := (s.ctx ++ [s.old], s.ctx ++ [s.new])

def Site.hunk (s : Site) : Edit.Hunk := ⟨s.ctx, s.old, s.new⟩

def invoke (rev : Nat) (x : Doc) (q : Edit.Command) : Option Doc :=
  (Edit.execute ⟨rev,x⟩ q).map BatchCommit.Snapshot.doc

def checked (rev : Nat) (x : Doc) (req : BatchResolve.Request) : Option Doc :=
  let s : BatchCommit.Snapshot := ⟨rev,x⟩
  (execute s s req).map BatchCommit.Snapshot.doc

/-- Exact location of a singleton hit. For Git we use only a hunk at
the advertised position. For Codex use the first exact contextual hit.
For LSP assume a valid position in this revision. -/
def locate (m : Method) (x : Doc) (s : Site) : Option Nat :=
  match m with
  | .aider | .codex => first x s.ctx 0 s.old
  | .git => if hit x s.ctx 0 s.old s.i then some s.i else none
  | .row => row id x s.i s.old
  | .snapshot => snapshot x x s.i
  | .lsp => position x s.i
  | _ => unique x s.ctx s.old

/-- Literal one-node rules with no captures. On the single-site paths
the supplied row always exists. Whole rewrites materialize all rows. -/
def one (m : Method) (rev : Nat) (x : Doc) (s : Site) : Option Doc :=
  match m with
  | .batchExact => checked rev x [s.pair]
  | .claude => invoke rev x (.claude s.hunk)
  | .codex => invoke rev x (.codex [s.hunk])
  | .row => invoke rev x (.row s.i s.old s.new)
  | .snapshot => invoke rev x (.snapshot x s.i s.new)
  | .whole => some (x.set s.i s.new)
  | .replaceAll | .regex | .ast => some (x.map fun a => if a = s.old then s.new else a)
  | _ => put x (locate m x s) s.new

/-- Two separated occurrences, both meant to change. The search methods
get separate distinguishing prefixes. The single span includes the gap.
Other original-coordinate methods resolve both before applying either. -/
def independent (m : Method) : Option Images :=
  let x := [1,2,0,3,2]
  let a : Site := ⟨1,2,9,[1]⟩
  let b : Site := ⟨4,2,9,[3]⟩
  let edited : Option Doc := match m with
    | .batchExact => checked 0 x [a.pair,b.pair]
    | .codex => invoke 0 x (.codex [a.hunk, b.hunk])
    | .span => BatchResolve.prepare x [([2,0,3,2],[9,0,3,9])]
    | .replaceAll | .regex | .ast => one m 0 x a
    | .whole => some ((x.set a.i a.new).set b.i b.new)
    | .claude | .peri | .aider => (one m 0 x a).bind fun t => one m 1 t b
    | _ => (put x (locate m x b) b.new).bind fun t => put t (locate m x a) a.new
  edited.map fun t => [t]

theorem same_final (m : Method) : independent m = some [[1,9,0,3,9]] := by
  cases m <;> decide

/-- The next site can depend on what is read. The initial file has no 4. -/
def stages (m : Method) (a : Site) (choose : Doc → Site) : Option Images :=
  (one m 0 [1,2] a).bind fun t => (one m 1 t (choose t)).map fun d => [t,d]

def dependent (m : Method) :=
  stages m ⟨0,1,4,[]⟩ fun t => ⟨0,t.headD 0,9,[]⟩

theorem all_read (m : Method) : dependent m = some [[4,2],[9,2]] := by
  cases m <;> decide

theorem premature :
    checked 0 [1,2] [([1],[4]),([4],[9])] = none ∧
    checked 0 [1,2] [([1],[9])] = some [9,2] := by decide

/-- Both versions are mandatory. With no second discriminator, even
fresh views can yield a wrong file. Global rules remain unscoped. -/
def conflict (m : Method) (ctx : Doc) :=
  stages m ⟨0,1,2,[]⟩ fun _ => ⟨1,2,9,ctx⟩

def bareResult : Method → Option Images
  | .codex | .aider => some [[2,2],[9,2]]
  | .replaceAll | .regex | .ast => some [[2,2],[9,9]]
  | .git | .row | .snapshot | .lsp | .whole => some [[2,2],[2,9]]
  | _ => none

theorem bare (m : Method) : conflict m [] = bareResult m := by
  cases m <;> decide

theorem with_context (m : Method) :
    conflict m [2] = some [[2,2],[2,9]] ↔
      m ≠ .replaceAll ∧ m ≠ .regex ∧ m ≠ .ast := by
  cases m <;> decide

/-- Compare executions of the selected bare variant only.
Even zero cost does not rescue a failed or misdirected bare second edit. -/
theorem ineligible (score : Metric) (m : Method) (xs : List Run)
    (missing : ∀ a ∈ xs, a.method = m → a.observed = conflict m [])
    (bad : bareResult m ≠ some [[2,2],[2,9]]) :
    m ∉ best score [[2,2],[2,9]] xs := by
  intro h
  obtain ⟨a,ha,hm,ok,_⟩ := (best_iff ..).mp h
  exact bad ((bare m).symm.trans ((missing a ha hm).symm.trans ok))

end H32.BatchCases

/-! Continuations after the *observed* intermediate version [2,2].
The first write is sunk. If its receipt already gave a usable current
snapshot, both strict methods may use it. Otherwise each must refresh.
No intervening writer is assumed during these finite continuations. -/
namespace H32.BatchPost

open Tokens BatchCommit BatchResolve

def old : Snapshot := ⟨0, Reprice.post.observed⟩
def live : Snapshot := ⟨1, Reprice.post.file⟩
def bare : Request := [([2], [9])]
def full : Request := [([2,2], [2,9])]

abbrev write := BatchExecution.execute

theorem observations :
    write old old [([1], [2])] = some live ∧
    prepare old.doc bare = some [1,9] ∧ write old live bare = none ∧
    prepare live.doc bare = none ∧ write live live bare = none ∧
    write live live full = some ⟨2, Impact.goal⟩ := by decide

/-- The snapshot ID in the write belongs to the frame. Success returns
both fixed and per-item fields. A rejection returns only its diagnostic. -/
structure Extra where
  frame : Turn
  mark : Turn
  labels : Nat
  stale : Nat

inductive Path where
  | prior (x : PostChoice.Path)
  | refresh | retry | readyBatch | readyTag

def current : Impact.State := ⟨live.doc, live.doc⟩

/-- A new read observes exactly the state left by the preceding attempt. -/
def observed (p : Reprice.Fields) (ready : Bool) : Path → Option Splice.Text
  | .prior x => some (Reprice.replay p Reprice.post (PostChoice.calls x)).1.file
  | .refresh => (write live live full).map Snapshot.doc
  | .retry =>
    let next := (write old live bare).getD live
    (write next next full).map Snapshot.doc
  | .readyBatch => if ready then (write live live full).map Snapshot.doc else none
  | .readyTag => if ready then (Reprice.apply current .tagged).map Impact.State.file else none

def valid (p : Reprice.Fields) (ready : Bool) (x : Path) :=
  observed p ready x = some Impact.goal

theorem valid_iff (p : Reprice.Fields) (ready : Bool) (x : Path) :
    valid p ready x ↔ match x with
      | .readyBatch | .readyTag => ready = true
      | _ => True := by
  cases x with
  | prior y =>
    have h := PostChoice.valid p y
    exact iff_true_intro (congrArg some h)
  | refresh | retry => exact iff_true_intro rfl
  | readyBatch | readyTag => cases ready <;> simp only [valid, observed] <;> decide

def success (p : Reprice.Fields) (b : Extra) : Turn :=
  (b.frame.1 + b.mark.1 + (p.context + p.old) + (p.context + p.new),
   b.frame.2 + b.mark.2)

def stale (p : Reprice.Fields) (b : Extra) : Turn :=
  (b.frame.1 + b.mark.1 + p.old + p.new, b.stale)

def trace (p : Reprice.Fields) (b : Extra) : Path → List Turn
  | .prior x => Reprice.trace p (PostChoice.calls x)
  | .refresh => [(p.read.1, p.read.2 + b.labels), success p b]
  | .retry => [stale p b, (p.read.1, p.read.2 + b.labels), success p b]
  | .readyBatch => [success p b]
  | .readyTag => [Reprice.measure p .tagged true]

def cost (p : Reprice.Fields) (b : Extra) (x : Path) := fresh (trace p b x)

theorem retry (p : Reprice.Fields) (b : Extra) :
    cost p b .retry = cost p b .refresh +
      (b.frame.1 + b.mark.1 + p.old + p.new + b.stale) := by
  simp [cost, fresh, trace, size, stale, Nat.add_comm]

def batch (ready : Bool) : Path := if ready then .readyBatch else .refresh
def tagged (ready : Bool) : Path := if ready then .readyTag else .prior .refresh

/-- Lowering the common refresh requirement can only reduce *marginal*
cost. To compare first-write protocols, also charge for their receipts. -/
theorem refresh_cost (p : Reprice.Fields) (b : Extra) :
    cost p b .refresh = cost p b .readyBatch + (size p.read + b.labels) ∧
    cost p b (.prior .refresh) = cost p b .readyTag + (size p.read + p.labels) := by
  simp only [cost, trace, PostChoice.calls, (Reprice.paths p).2.2.1]
  simp [fresh, size, Reprice.measure, Reprice.frame, Reprice.payload]
  omega

def least (p : Reprice.Fields) (b : Extra) (ready : Bool) :=
  min (cost p b (.prior .literal)) (min (cost p b (.prior .patch))
    (min (cost p b (tagged ready)) (cost p b (batch ready))))

theorem lower_iff (p : Reprice.Fields) (b : Extra) (ready : Bool) (z : Nat) :
    (∀ x, valid p ready x → z ≤ cost p b x) ↔ z ≤ least p b ready := by
  simp only [least, Nat.le_min]
  constructor
  · intro h
    exact ⟨h _ ((valid_iff ..).mpr trivial), h _ ((valid_iff ..).mpr trivial),
      h _ (by cases ready <;> simp [valid_iff, tagged]),
      h _ (by cases ready <;> simp [valid_iff, batch])⟩
  · rintro ⟨hc, hp, ht, hb⟩ x hx
    obtain ⟨rb, rt⟩ := refresh_cost p b
    have hz : z ≤ cost p b .refresh := by
      cases ready
      · exact hb
      · change z ≤ cost p b .readyBatch at hb
        omega
    cases x with
    | prior y =>
      apply Nat.le_trans _ (PostChoice.lower p y)
      refine Nat.le_min.mpr ⟨hc, Nat.le_min.mpr ⟨hp, ?_⟩⟩
      change z ≤ cost p b (.prior .refresh)
      cases ready
      · exact ht
      · change z ≤ cost p b .readyTag at ht
        omega
    | refresh => exact hz
    | retry => rw [retry]; exact Nat.le_trans hz (Nat.le_add_right _ _)
    | readyBatch => rw [show ready = true from (valid_iff ..).mp hx] at hb; exact hb
    | readyTag => rw [show ready = true from (valid_iff ..).mp hx] at ht; exact ht

theorem attained (p : Reprice.Fields) (b : Extra) (ready : Bool) :
    ∃ x, valid p ready x ∧ cost p b x = least p b ready := by
  apply Classical.byContradiction
  intro h
  have hl := (lower_iff p b ready _).mpr (Nat.le_refl (least p b ready))
  have bad : least p b ready + 1 ≤ least p b ready := by
    apply (lower_iff p b ready _).mp
    intro x hx
    have ne : cost p b x ≠ least p b ready := fun e => h ⟨x, hx, e⟩
    have := hl x hx
    omega
  omega

def Optimal (p : Reprice.Fields) (b : Extra) (ready : Bool) (x : Path) :=
  valid p ready x ∧ ∀ y, valid p ready y → cost p b x ≤ cost p b y

theorem optimal_iff (p : Reprice.Fields) (b : Extra) (ready : Bool) (x : Path) :
    Optimal p b ready x ↔ valid p ready x ∧ cost p b x = least p b ready := by
  rw [Optimal, lower_iff]
  apply and_congr_right
  intro hx
  have hl := (lower_iff p b ready _).mpr (Nat.le_refl (least p b ready)) x hx
  omega

def read (p : Reprice.Fields) (ready : Bool) (labels : Nat) :=
  if ready then 0 else size p.read + labels

theorem prices (p : Reprice.Fields) (b : Extra) (ready : Bool) :
    cost p b (.prior .literal) = p.new + (size p.literal + p.old + 2*p.context) ∧
    cost p b (.prior .patch) =
      p.new + (size p.patch + p.marks + p.context + p.old + 2*p.edges) ∧
    cost p b (tagged ready) =
      p.new + (read p ready p.labels + size p.snapshot + p.anchor + p.edges) ∧
    cost p b (batch ready) =
      p.new + (read p ready b.labels + size b.frame + size b.mark + p.old + 2*p.context) := by
  obtain ⟨c, a, t, _⟩ := Reprice.paths p
  cases ready <;>
    simp [cost, batch, tagged, trace, PostChoice.calls, c, a, t, fresh,
      success, size, read, Reprice.measure, Reprice.payload, Reprice.frame] <;> omega

theorem minimum (p : Reprice.Fields) (b : Extra) (ready : Bool) :
    least p b ready = p.new + min (size p.literal + p.old + 2*p.context)
      (min (size p.patch + p.marks + p.context + p.old + 2*p.edges)
        (min (read p ready p.labels + size p.snapshot + p.anchor + p.edges)
          (read p ready b.labels + size b.frame + size b.mark + p.old + 2*p.context))) := by
  obtain ⟨c, a, t, w⟩ := prices p b ready
  rw [least, c, a, t, w]
  simp only [Nat.add_min_add_left]

/-- Here batch and ordinary exact use the same disambiguating fragment.
With one site left, only the frame, marker and any extra read distinguish them. -/
theorem batch_iff (p : Reprice.Fields) (b : Extra) (ready : Bool) :
    let k := read p ready b.labels + size b.frame + size b.mark
    Optimal p b ready (batch ready) ↔
      k ≤ size p.literal ∧
      k + p.context ≤ size p.patch + p.marks + 2*p.edges ∧
      k + p.old + 2*p.context ≤ read p ready p.labels + size p.snapshot + p.anchor + p.edges := by
  intro k
  have ok : valid p ready (batch ready) := by cases ready <;> simp [batch, valid_iff]
  rw [Optimal, and_iff_right ok, lower_iff, minimum, (prices p b ready).2.2.2,
    Nat.add_le_add_iff_left, Nat.le_min, Nat.le_min, Nat.le_min]
  unfold k
  omega

theorem retry_iff (p : Reprice.Fields) (b : Extra) (ready : Bool) :
    Optimal p b ready .retry ↔ Optimal p b ready .refresh ∧
      b.frame.1 + b.mark.1 + p.old + p.new + b.stale = 0 := by
  have ok : valid p ready .refresh := (valid_iff ..).mpr trivial
  have hl := (lower_iff p b ready _).mpr (Nat.le_refl (least p b ready)) _ ok
  simp only [optimal_iff, valid_iff, true_and, retry]
  omega

/-- If the only change to the first write is a more informative receipt,
its premium must fit both the savings against refreshing and the ceiling
imposed by the two continuations that need no snapshot. -/
theorem receipt_iff (p : Reprice.Fields) (b : Extra) (premium : Nat) :
    let cap := min (size p.literal + p.old + 2*p.context)
      (size p.patch + p.marks + p.context + p.old + 2*p.edges)
    let h := size p.snapshot + p.anchor + p.edges
    let w := size b.frame + size b.mark + p.old + 2*p.context
    premium + least p b true < least p b false ↔
      premium + min h w < cap ∧
      premium + min h w < min (size p.read + p.labels + h) (size p.read + b.labels + w) := by
  intro cap h w
  have form (ready : Bool) :
      least p b ready = p.new + min cap
        (min (read p ready p.labels + h) (read p ready b.labels + w)) := by
    simp only [minimum, cap, h, w, Nat.min_assoc, Nat.add_assoc]
  rw [form, form]
  simp only [read, if_true, Bool.false_eq_true, if_false, Nat.zero_add]
  generalize min h w = hot
  generalize min (size p.read + p.labels + h) (size p.read + b.labels + w) = cold
  omega

end H32.BatchPost

namespace H32.Information

open Locator

/-- Acknowledged replacement of 1 by 2. A hidden formatter may then turn
2 into 3. For exact old-row → 9, only the affected row needs new evidence.
The shared action on the other row produces two different valid files. -/
theorem hidden_write :
    let post := fun b : Bool => [if b then 3 else 2, 4]
    let ok := fun i b old => put (post b) (unique (post b) [] old) 9 = some ((post b).set i 9)
    let all := fun _ : Bool => True
    let ack := fun _ : Bool => true
    put [1,4] (unique [1,4] [] 1) 2 = some (post false) ∧
    put (post false) (unique (post false) [] 2) 3 = some (post true) ∧
    ¬ Sufficient all (ok 0) ack ∧
    Sufficient all (ok 0) (fun b => (post b).headD 0) ∧
    Sufficient all (ok 1) ack ∧ (post false).set 1 9 ≠ (post true).set 1 9 := by
  intro post ok all ack
  refine ⟨rfl, rfl, ?_, ⟨id, ?_⟩, ⟨fun _ => 4, ?_⟩, by decide⟩
  · apply conflict all (ok 0) ack (a := false) (b := true) trivial trivial rfl
    intro q h₁ h₂
    have need (b : Bool) (h : ok 0 b q) : (post b)[0]? = some q := by
      have pos := (correct_iff (x := post b) (i := 0)
        (old := if b then 3 else 2) rfl (by cases b <;> decide) _).mp h
      exact ((candidate_iff ..).mp ((unique_iff ..).mp pos).1).2.2
    have same := (need false h₁).trans (need true h₂).symm
    exact (by decide : (2 : Nat) ≠ 3) (Option.some.inj same)
  · intro b _; cases b <;> rfl
  · intro b _; cases b <;> rfl

end H32.Information

namespace H32.Series

open Flow Edit
open BatchCommit (Snapshot)

/-- One-row snapshot protocol, with no hidden changes. Each call asks
to increment the value in the caller's view. -/
def state (k : Nat) : Snapshot := ⟨k,[k]⟩
def inc : Plan := fun v _ => .snapshot v.doc 0 (v.doc.headD 0 + 1)
def stages (n : Nat) := List.replicate n (quiet inc)

/-- Calls, reads including the initial one, errors, and the entire final snapshot. -/
def counts (t : Trace) := (t.log.length, t.reads.length, t.errors, t.final)

private def add (r e : Nat) (s : Nat × Nat × Nat × Snapshot) :=
  (s.1 + 1, s.2.1 + r, s.2.2.1 + e, s.2.2.2)

private theorem fresh (p : Policy) (k n : Nat) (a : Option Reply) :
    counts (run p (state k) none a (stages (n+1))) =
    add 1 0 (counts (run p (state (k+1))
      (p (state k) (.snapshot [k] 0 (k+1)) ⟨true,[]⟩) (some ⟨true,[]⟩) (stages n))) := by
  simp [stages, List.replicate_succ, run, counts, Trace.errors, add, List.countP_cons,
    Event.result, Event.ack, quiet, state, inc, after, reply, execute, write, Locator.put,
    Locator.snapshot, Locator.position, Reply.toolError]

private theorem stale (p : Policy) (k n : Nat) (a : Option Reply) :
    counts (run p (state (k+1)) (some (state k)) a (stages (n+1))) =
    add 0 1 (counts (run p (state (k+1))
      (p (state k) (.snapshot [k] 0 (k+1)) ⟨false,[]⟩) (some ⟨false,[]⟩) (stages n))) := by
  simp [stages, List.replicate_succ, run, counts, Trace.errors, add, List.countP_cons,
    Event.result, Event.ack, quiet, state, inc, after, reply, execute, write, Locator.put,
    Locator.snapshot, Locator.position, Reply.toolError]

private theorem rates (k n : Nat) (a : Option Reply) :
    counts (run always (state k) none a (stages n)) = (n,n,0,state (k+n)) ∧
    counts (run keep (state (k+1)) (some (state k)) a (stages n)) = (n,0,n,state (k+1)) ∧
    counts (run onError (state k) none a (stages (2*n+1))) =
      (2*n+1,n+1,n,state (k+n+1)) := by
  induction n generalizing k a with
  | zero => rw [fresh]; exact ⟨rfl,rfl,rfl⟩
  | succ n ih =>
    rw [Nat.mul_succ, show 2*n+2+1 = (2*n+1)+1+1 from rfl, fresh, stale, fresh]
    simp only [always, keep, onError, Reply.toolError, Bool.not_true, Bool.false_eq_true,
      ↓reduceIte, stale, Bool.not_false, (ih (k+1) (some ⟨true,[]⟩)).1,
      (ih k (some ⟨false,[]⟩)).2.1, (ih (k+1) (some ⟨false,[]⟩)).2.2]
    simp [add, Nat.add_assoc, Nat.add_comm, Nat.add_left_comm]

theorem increments (n : Nat) :
    counts (start always (state 0) (stages (n+1))) = (n+1,n+1,0,state (n+1)) ∧
    counts (start replay (state 0) (stages (n+1))) = (n+1,1,0,state (n+1)) ∧
    counts (start onError (state 0) (stages (2*n+1))) = (2*n+1,n+1,n,state (n+1)) ∧
    counts (start keep (state 0) (stages (n+1))) = (n+1,1,n,state 1) := by
  have full := (rates 0 (n+1) none).1
  have retry := (rates 0 n none).2.2
  simp only [Nat.zero_add] at full retry
  refine ⟨full, ?_, retry, ?_⟩
  · have eq := equivalent (state 0) (List.replicate (n+1) inc)
    simp only [List.map_replicate, List.isEmpty_replicate, Nat.succ_ne_zero,
      decide_false, Bool.false_eq_true, ↓reduceIte] at eq
    rw [stages, eq]
    simp only [start, counts, Trace.errors, Prod.mk.injEq] at full ⊢
    exact ⟨full.1, rfl, full.2.2⟩
  · rw [start, fresh]
    simp only [keep, (rates 0 n (some ⟨true,[]⟩)).2.1]
    rfl

end H32.Series

/-! Cross-checks use the same methods as the unbounded laws above. -/
namespace H32.Series

open Flow Edit
open BatchCommit (Snapshot)

/-- Only the accepted edit changes the local image. The next request depends
on the actual mask. A policy triggered only by total rejection misses that
a mixed publication already advanced the base. -/
theorem mixed_then_retry :
    let s : Snapshot := ⟨0,[1,2]⟩
    let a : Plan := fun v _ => .batch v [([1],[7,8]),([4],[9])]
    let b : Plan := fun v prev =>
      if prev.map Reply.items = some [true,false] then .batch v [([2],[9])] else .batch v []
    let fs := [quiet a,quiet b]
    let r := start replay s fs
    let k := start onError s fs
    counts r = (2,1,0,⟨2,[7,8,9]⟩) ∧ r.mixed = 1 ∧
      counts k = (2,1,1,⟨1,[7,8,2]⟩) ∧ k.mixed = 1 ∧
      (start always s fs).log = r.log := by decide

/-- After 1→2 the target is the original second row. All callers have read
the current [2,2]. Rebuilding the evidence and simply repeating the request
are distinct actions. -/
theorem refreshed :
    let s := after ⟨0,[1,2]⟩ (.claude ⟨[],1,2⟩)
    let test := fun q => judge [2,9] ⟨s,q⟩
    test (.claude ⟨[],2,9⟩) = .rejected ∧
    test (.batch s [([2],[9])]) = .rejected ∧
    test (.codex [⟨[],2,9⟩]) = .wrong ∧
    test (.row 1 2 9) = .correct ∧ test (.snapshot s.doc 1 9) = .correct ∧
    test (.claude ⟨[2],2,9⟩) = .correct ∧
    test (.codex [⟨[2],2,9⟩]) = .correct ∧
    test (.batch s [([2,2],[2,9])]) = .correct := by decide

/-- An outside writer creates a duplicate at the start. A later row update
still succeeds and returns the predicted receipt. A stale caller therefore
omits the context needed by the last hunk. Even the *entire* reply history
agrees with the always-read history; no error signal warns of the wrong edit. -/
theorem silent_drift :
    let s : Snapshot := ⟨0,[1,2,3]⟩
    let fs : List Round := [
      quiet (fun _ _ => .row 0 1 4),
      ⟨fun _ _ => .row 1 2 6, fun v => ⟨v.rev+1,v.doc.set 0 3⟩⟩,
      quiet (fun v _ => .codex [⟨if v.doc.head? = some 3 then [6] else [],3,7⟩])]
    let a := start always s fs
    let r := start replay s fs
    a.log.map Event.ack = r.log.map Event.ack ∧
      counts a = (3,3,0,⟨4,[3,6,7]⟩) ∧ counts r = (3,1,0,⟨4,[7,6,3]⟩) := by decide

end H32.Series
