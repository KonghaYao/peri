import H32.Locator
import H32.Tokens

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
