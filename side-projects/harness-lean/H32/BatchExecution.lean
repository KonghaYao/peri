import H32.BatchResolve
import H32.BatchCommit
import H32.BatchFields
import H32.Peri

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
  publish base live (prepare base.doc req)

theorem execute_iff (base live next : Snapshot) (req : Request) :
    execute base live req = some next ↔
    live = base ∧ Target base.doc req next.doc ∧ next.rev = base.rev + 1 := by
  rw [execute, publish_iff, prepare_iff]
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
