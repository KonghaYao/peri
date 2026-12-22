import H32.BatchExecution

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
