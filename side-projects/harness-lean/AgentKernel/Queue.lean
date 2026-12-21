import AgentKernel.MQ

/-! A serial, eligible FIFO lane. Each token denotes a stable delivery ID.
The FIFO inputs are already accepted in lane order. Service means successful
handoff, not a model response. The optional capacity gate is a proposed policy. -/
namespace AgentKernel.Queue

def next (q a s : Nat) := q + a - s

def serve (q a : List Nat) (s : Nat) := (q ++ a).take s

def wait (q a : List Nat) (s : Nat) := (q ++ a).drop s

theorem balance (q a s : Nat) : next q a s + min s (q+a) = q+a := by
  unfold next
  omega

theorem wait_length (q a : List Nat) (s : Nat) :
    (wait q a s).length = next q.length a.length s := by simp [wait, next]

theorem serve_length (q a : List Nat) (s : Nat) :
    (serve q a s).length = min s (q.length + a.length) := by simp [serve]

theorem rejoin (q a : List Nat) (s : Nat) : serve q a s ++ wait q a s = q ++ a :=
  List.take_append_drop _ _

abbrev Arrivals := Nat → List Nat
abbrev Service := Nat → Nat

def pending (q : List Nat) (a : Arrivals) (s : Service) : Nat → List Nat
  | 0 => q
  | n+1 => wait (pending q a s n) (a n) (s n)

def out (q : List Nat) (a : Arrivals) (s : Service) : Nat → List Nat
  | 0 => []
  | n+1 => out q a s n ++ serve (pending q a s n) (a n) (s n)

def total (s : Service) : Nat → Nat
  | 0 => 0
  | n+1 => total s n + s n

/-- duplicate means the identity is occupied. The MQ payload/owner check
still distinguishes a matching retry from a conflict. -/
inductive Admission where
  | duplicate | busy | accept
  deriving DecidableEq, Repr

def offer (cap : Nat) (q seen : List Nat) (d : Nat) : Admission :=
  if d ∈ q ∨ d ∈ seen then .duplicate
  else if q.length < cap then .accept else .busy

theorem accept_iff (cap : Nat) (q seen : List Nat) (d : Nat) :
    offer cap q seen d = .accept ↔ d ∉ q ∧ d ∉ seen ∧ q.length < cap := by
  by_cases h : d ∈ q <;> by_cases g : d ∈ seen <;> by_cases j : q.length < cap <;>
    simp [offer, h, g, j, Nat.not_lt] <;> omega

theorem busy_iff (cap : Nat) (q seen : List Nat) (d : Nat) :
    offer cap q seen d = .busy ↔ d ∉ q ∧ d ∉ seen ∧ cap ≤ q.length := by
  by_cases h : d ∈ q <;> by_cases g : d ∈ seen <;> by_cases j : q.length < cap <;>
    simp [offer, h, g, j, Nat.not_lt] <;> omega

end AgentKernel.Queue
