import H32.Cost
import H32.Locator
import H32.Splice

/-! Least cost over a fixed sequence of required file images. A stage is
one observable boundary, not necessarily one tool call. The finite menu
contains only supplied plans, not every possible encoding. -/
namespace H32.Schedule

open Cost (Exchange Weights bill bytes)
open Locator (Doc)

/-- Observation requirements and update guarantees are inputs. A strategy
can include a read in its own trace instead of requiring an existing view. -/
structure Route where
  needsView : Bool
  leavesView : Bool
  apply : Doc → Option Doc
  trace : List Exchange

structure Stage where
  target : Doc
  routes : List Route

/-- An independently specified witness: a sequence of feasible routes
meeting every required intermediate state and staying within budget. -/
def Feasible (p : Weights) (doc : Doc) (known : Bool) (budget : Nat) : List Stage → Prop
  | [] => True
  | g :: gs => ∃ a ∈ g.routes, (a.needsView = false ∨ known = true) ∧
    a.apply doc = some g.target ∧ ∃ rest,
      bill p a.trace + rest ≤ budget ∧ Feasible p g.target a.leavesView rest gs

abbrev Table := Option Nat × Option Nat

def lookup (t : Table) (known : Bool) := if known then t.2 else t.1

def cheaper : Option Nat → Option Nat → Option Nat
  | none, y => y
  | x, none => x
  | some x, some y => some (min x y)

def quote (p : Weights) (doc target : Doc) (known : Bool) (tail : Table) (a : Route) :=
  if (a.needsView = false ∨ known = true) ∧ a.apply doc = some target
  then (lookup tail a.leavesView).map (bill p a.trace + ·)
  else none

def scan (p : Weights) (doc target : Doc) (known : Bool) (tail : Table) (rs : List Route) :=
  (rs.map (quote p doc target known tail)).foldr cheaper none

/-- Both continuation costs are computed once per boundary. -/
def solve (p : Weights) (doc : Doc) : List Stage → Table
  | [] => (some 0, some 0)
  | g :: gs =>
    let tail := solve p g.target gs
    (scan p doc g.target false tail g.routes, scan p doc g.target true tail g.routes)

def fits (x : Option Nat) (b : Nat) := ∃ n, x = some n ∧ n ≤ b

theorem cheaper_iff (x y : Option Nat) (b : Nat) :
    fits (cheaper x y) b ↔ fits x b ∨ fits y b := by
  cases x <;> cases y <;> simp [fits, cheaper] <;> omega

theorem scan_iff (p doc target k tail rs b) :
    fits (scan p doc target k tail rs) b ↔
    ∃ a ∈ rs, fits (quote p doc target k tail a) b := by
  induction rs with
  | nil => simp [scan, fits]
  | cons a rs ih =>
    change fits (cheaper _ (scan p doc target k tail rs)) b ↔ _
    rw [cheaper_iff, ih]
    simp

theorem quote_iff (p doc target k tail a b) :
    fits (quote p doc target k tail a) b ↔
      (a.needsView = false ∨ k = true) ∧ a.apply doc = some target ∧
      ∃ r, bill p a.trace + r ≤ b ∧ fits (lookup tail a.leavesView) r := by
  unfold quote
  split
  next h =>
    simp only [h.1, h.2, true_and]
    cases lookup tail a.leavesView <;> simp [fits]
    constructor
    · exact fun le => ⟨_, le, Nat.le_refl _⟩
    · rintro ⟨r, h₁, h₂⟩; omega
  next h =>
    constructor
    · simp [fits]
    · rintro ⟨x,y,_⟩; exact False.elim (h ⟨x,y⟩)

theorem optimal (p doc gs k b) :
    fits (lookup (solve p doc gs) k) b ↔ Feasible p doc k b gs := by
  induction gs generalizing doc k b with
  | nil => cases k <;> simp [solve, lookup, Feasible, fits]
  | cons g gs ih =>
    have step : lookup (solve p doc (g::gs)) k =
        scan p doc g.target k (solve p g.target gs) g.routes := by cases k <;> rfl
    rw [step, scan_iff, Feasible]
    simp only [quote_iff, ih]

theorem minimum {p doc gs k n} (h : lookup (solve p doc gs) k = some n) :
    Feasible p doc k n gs ∧ ∀ b, Feasible p doc k b gs → n ≤ b := by
  refine ⟨(optimal ..).mp ⟨n,h,Nat.le_refl _⟩, ?_⟩
  intro b ok
  obtain ⟨m, hm, le⟩ := (optimal ..).mpr ok
  rwa [Option.some.inj (h.symm.trans hm)]

def localWrite (keep : Bool) (fee : Nat) : Route :=
  ⟨false,keep,fun d => Locator.put d (Locator.unique d [] 1) 2,[⟨1,fee⟩]⟩

def follow (need : Bool) (extra : List Exchange) : Route :=
  ⟨need,true,fun d => Locator.put d (Locator.first d [2] 0 2) 3,extra ++ [⟨2,0⟩]⟩

/-- Writing 1 → 2 creates a duplicate. The next required write targets
the second 2. A one-byte first-hit operation would succeed at the wrong row. -/
def last : Stage := ⟨[2,3],[
  ⟨false,false,fun d => Locator.put d (Locator.first d [] 0 2) 3,[⟨1,0⟩]⟩,
  follow true [], follow false [⟨1,9⟩]]⟩

def demo (receipt : Nat) : List Stage :=
  [⟨[2,2],[localWrite false 0, localWrite true receipt]⟩,last]

theorem lookahead (receipt : Nat) :
    lookup (solve bytes [1,2] (demo receipt)) false = some (3 + min receipt 10) := by
  have suffix : solve bytes [2,2] [last] = (some 12,some 2) := by decide
  have step : lookup (solve bytes [1,2] (demo receipt)) false =
      scan bytes [1,2] [2,2] false (solve bytes [2,2] [last])
        [localWrite false 0, localWrite true receipt] := rfl
  rw [step, suffix]
  have first : Locator.put [1,2] (Locator.unique [1,2] [] 1) 2 = some [2,2] := by decide
  simp [scan, localWrite, quote, first, lookup, bill, Cost.charge, bytes, cheaper]
  omega

/-- One compound operation is admissible only if the intermediate image
is not required. This menu permits the direct rewrite for the final goal. -/
theorem observable_boundary :
    let direct : Route := ⟨false,true,fun d => Splice.run d [⟨0,[1,2],[2,3]⟩],[⟨2,0⟩]⟩
    lookup (solve bytes [1,2] [⟨[2,3],[direct]⟩]) false = some 2 ∧
    lookup (solve bytes [1,2] [⟨[2,2],[direct]⟩,last]) false = none := by decide

end H32.Schedule
