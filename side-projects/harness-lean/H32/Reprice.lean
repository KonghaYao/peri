import H32.Impact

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
