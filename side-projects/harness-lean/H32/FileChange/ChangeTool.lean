import H32.FileChange.Edit

/-! Single-file preparation. Programs describe a guarded, deterministic
subset of local scripts. Steps run on a private image. Shell parsing,
permissions, processes and the atomicity of a real shell are out of scope. -/
namespace H32.FileChange

open Locator (Doc)
open BatchCommit (Snapshot)

inductive Input where
  | literal (expected : Doc)
  | seq (start count : Nat)
  deriving DecidableEq, Repr

def Input.expand : Input → Doc
  | .literal d => d
  | .seq start count => List.range' start count

inductive Rule where
  | erase (start count : Nat)
  | fill (value : Nat)
  | add (delta : Nat)
  deriving DecidableEq, Repr

/-- The local interpreter cannot access task goals or other files. -/
def Rule.apply (doc : Doc) : Rule → Option Doc
  | .erase start count =>
    if 0 < count ∧ start + count ≤ doc.length then
      some (doc.take start ++ doc.drop (start+count))
    else none
  | .fill value => some (doc.map fun _ => value)
  | .add delta => some (doc.map fun x => x + delta)

structure Program where
  input : Input
  steps : List Rule
  deriving DecidableEq, Repr

def Program.run (p : Program) (doc : Doc) : Option Doc :=
  if p.steps ≠ [] ∧ doc = p.input.expand then p.steps.foldlM Rule.apply doc else none

inductive Tool where
  | edit (cmd : Edit.Command)
  | literal (old new : Doc) (all : Bool)
  | bash (program : Program)
  deriving DecidableEq, Repr

/-- Only the enclosing job publishes a new revision. The bitmap records
the rows of the request admitted by partial Batch Exact. -/
def Tool.run (tool : Tool) (s : Snapshot) : Option (Doc × List Bool) :=
  match tool with
  | .edit cmd => (Edit.execute s cmd).map fun t => (t.doc, (Edit.reply s cmd).items)
  | .literal old new all => (Frontier.apply s.doc (old,new) all).map fun d => (d, [])
  | .bash p => (p.run s.doc).map fun d => (d, [])

theorem Tool.edit_iff (s : Snapshot) (c : Edit.Command) :
    ((Tool.edit c).run s).isSome ↔ Edit.Ready s c := by
  rw [← Edit.ready_iff]
  simp [run, Edit.reply]

theorem Tool.bitmap (s base : Snapshot) (xs : BatchResolve.Request)
    (d : Doc) (bits : List Bool)
    (ok : (Tool.edit (.batch base xs)).run s = some (d,bits)) (i : Nat) :
    bits[i]? = some true ↔ s = base ∧ (Partial.mask base.doc 0 xs)[i]? = some true := by
  simp [Tool.run, Edit.reply] at ok
  obtain ⟨_,_,_,eq⟩ := ok
  rw [← eq, Partial.receipt_iff]

/-- A late failure in a private pipeline never returns the earlier image. -/
theorem Program.late_failure (guard : Input) (before after : List Rule) (s : Snapshot)
    (mid : Doc) (h : before.foldlM Rule.apply s.doc = some mid)
    (bad : after.foldlM Rule.apply mid = none) :
    (Tool.bash ⟨guard, before ++ after⟩).run s = none := by
  simp [Tool.run, run, List.foldlM_append, h, bad]

theorem Program.guard (p : Program) (s : Snapshot) (stale : s.doc ≠ p.input.expand) :
    (Tool.bash p).run s = none := by
  simp [Tool.run, run, stale]

/-- Generate one expected sequence, then drop its n interior rows.
The expected body is checked even on rows that would be deleted. -/
theorem Program.interior (n : Nat) (positive : 0 < n) (s : Snapshot) :
    (Tool.bash ⟨.seq 0 (n+2), [.erase 1 n]⟩).run s = some ([0,n+1],[]) ↔
      s.doc = List.range (n+2) := by
  by_cases eq : s.doc = List.range (n+2)
  · have shape : s.doc = 0 :: (List.range' 1 n ++ [n+1]) := by
      rw [eq, List.range_eq_range', List.range'_succ, List.range'_1_concat, Nat.add_comm 1 n]
    have guard : s.doc = (Input.seq 0 (n+2)).expand := eq.trans List.range_eq_range'
    rw [Tool.run,run,if_pos ⟨by simp,guard⟩,iff_true_intro eq]
    simp [Rule.apply,shape,positive,Nat.add_comm 1 n]
  · have stale : s.doc ≠ (Input.seq 0 (n+2)).expand := by
      simpa [Input.expand, List.range_eq_range'] using eq
    rw [guard _ _ stale]
    simp [eq]

theorem Program.uniform (start n v : Nat) (s : Snapshot) :
    (Tool.bash ⟨.seq start n,[.fill v]⟩).run s = some (List.replicate n v,[]) ↔
      s.doc = List.range' start n := by
  simp [Tool.run,run,Input.expand,Rule.apply,List.map_const']
  intro eq
  simp [eq]

/-- Checking afterwards cannot recover an omitted guard. A different
interior value produces exactly the same output under unguarded deletion. -/
theorem examples :
    (Tool.bash ⟨.seq 0 66,[.erase 1 64]⟩).run ⟨0,List.range 66⟩ = some ([0,65],[]) ∧
    (Tool.bash ⟨.seq 1 12,[.fill 0]⟩).run ⟨0,List.range' 1 12⟩ =
      some (List.replicate 12 0,[]) ∧
    Rule.apply [0,8,2] (.erase 1 1) = Rule.apply [0,1,2] (.erase 1 1) ∧
    (Tool.bash ⟨.seq 0 3,[.erase 1 1]⟩).run ⟨0,[0,8,2]⟩ = none ∧
    (Tool.bash ⟨.seq 1 3,[.add 2,.erase 1 1]⟩).run ⟨0,[1,2,3]⟩ = some ([3,5],[]) ∧
    (Tool.bash ⟨.seq 1 3,[.add 2,.erase 1 3]⟩).run ⟨0,[1,2,3]⟩ = none := by
  exact ⟨(Program.interior 64 (by decide) _).mpr rfl, (Program.uniform ..).mpr rfl,
    by decide, by decide, by decide, by decide⟩

end H32.FileChange
