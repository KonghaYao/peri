import H32.Protocols

/-! Field counts for accepted edit paths. Every entry in a payload list
is one occurrence, so sending an unchanged field twice is observable.
All counts are symbolic. Additivity is an assumption at field boundaries.
A batch has k+1 sites of equal field lengths, not necessarily equal text. -/
namespace H32.Fields

open Tokens

structure Task where
  read : Turn
  exact : Turn
  old : Nat
  new : Nat
  edge : Nat
  unique : Nat

/-- Each f is the fixed request envelope paired with the fixed reply.
The response component of a per-site marker is a refreshed anchor, if any. -/
def emit (f : Turn) (parts : List Nat) : Turn := (f.1 + parts.sum, f.2)

def site (parts : List Nat) (mark : Turn) := emit mark parts

def merge (f : Turn) (items : List Turn) : Turn :=
  (f.1 + (items.map Prod.fst).sum, f.2 + (items.map Prod.snd).sum)

def batch (s : Task) (f : Turn) (labels k : Nat) (once : List Nat) (item : Turn) :=
  [Protocols.marked s.read labels, merge (emit f once) (List.replicate (k+1) item)]

def literal (s : Task) (f : Turn) (u : Nat) : Turn :=
  emit f [s.old, u, s.new, u]

def separate (s : Task) (f : Turn) (u k : Nat) :=
  s.read :: List.replicate (k+1) (literal s f u)

def claude (s : Task) (k : Nat) := separate s s.exact s.unique k

/-- The part of one literal exchange other than the changed old and new text. -/
def allowance (s : Task) := size s.exact + 2 * s.unique

theorem batch_sum (s : Task) (f : Turn) (labels k : Nat) (once : List Nat) (item : Turn) :
    fresh (batch s f labels k once item) =
      size s.read + labels + size f + once.sum + (k+1)*size item := by
  simp only [fresh, batch, List.map_cons, List.map_nil, List.sum_cons, List.sum_nil,
    Protocols.marked_size, merge, emit, List.map_replicate, List.sum_replicate_nat]
  simp only [size, Nat.mul_add]
  omega

theorem separate_sum (s : Task) (f : Turn) (u k : Nat) :
    fresh (separate s f u k) = size s.read + (k+1)*(size f + s.old + s.new + 2*u) := by
  simp only [fresh, separate, List.map_cons, List.sum_cons, List.map_replicate,
    List.sum_replicate_nat, literal, emit, List.sum_nil, size, Nat.mul_add]
  simp only [Nat.mul_two, Nat.mul_left_comm (k+1) 2 u]
  omega

theorem baseline (s : Task) (k : Nat) :
    fresh (claude s k) = size s.read + (k+1)*(allowance s + s.old + s.new) := by
  rw [claude, separate_sum, allowance]
  simp only [Nat.mul_add]
  omega

theorem peri (s : Task) (f : Turn) (u k : Nat) :
    fresh (separate s f u k) < fresh (claude s k) ↔
      size f + 2*u < allowance s := by
  rw [separate_sum, baseline, Nat.add_lt_add_iff_left, Nat.mul_lt_mul_left (by omega)]
  omega

/-- E.g. Codex apply_patch and unified diff. Unchanged parts *in* the
changed line are sent on both sides. External lines are sent only once. -/
def patch (s : Task) (f a : Turn) (c k : Nat) :=
  batch s f 0 k [] (site [c, s.old, s.edge, s.new, s.edge] a)

theorem patch_iff (s : Task) (f a : Turn) (c k : Nat) :
    fresh (patch s f a c k) < fresh (claude s k) ↔
      size f + (k+1)*(2*s.edge+c+size a) < (k+1)*allowance s := by
  rw [patch, batch_sum, baseline]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add,
    Nat.mul_left_comm (k+1) 2 s.edge]
  omega

/-- SEARCH and REPLACE each include the surrounding literals. In a
capture format, retained is just the edge still rendered literally. -/
def paired (s : Task) (f a : Turn) (retained c k : Nat) :=
  batch s f 0 k [] (site [c, retained, s.old, c, retained, s.new] a)

theorem paired_iff (s : Task) (f a : Turn) (retained c k : Nat) :
    fresh (paired s f a retained c k) < fresh (claude s k) ↔
      size f + (k+1)*(2*(retained+c)+size a) < (k+1)*allowance s := by
  rw [paired, batch_sum, baseline]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add,
    Nat.mul_left_comm (k+1) 2 retained, Nat.mul_left_comm (k+1) 2 c]
  omega

/-- Row and snapshot forms send the whole new line. Anchors include
variable receipt fields, excluding a once-per-file receipt in f. -/
def anchored (s : Task) (f a : Turn) (labels k : Nat) :=
  batch s f labels k [] (site [s.new, s.edge] a)

theorem anchored_iff (s : Task) (f a : Turn) (labels k : Nat) :
    fresh (anchored s f a labels k) < fresh (claude s k) ↔
      labels + size f + (k+1)*(s.edge+size a) < (k+1)*(allowance s+s.old) := by
  rw [anchored, batch_sum, baseline]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add]
  omega

/-- Exact column ranges have neither old text nor unchanged line edges. -/
def ranges (s : Task) (f a : Turn) (k : Nat) :=
  batch s f 0 k [] (site [s.new] a)

theorem ranges_iff (s : Task) (f a : Turn) (k : Nat) :
    fresh (ranges s f a k) < fresh (claude s k) ↔
      size f + (k+1)*size a < (k+1)*(allowance s+s.old) := by
  rw [ranges, batch_sum, baseline]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add]
  omega

/-- gaps counts the unchanged material between the first and last
changes, and outside counts a separate unique context for the span. -/
def span (s : Task) (gaps outside k : Nat) :=
  batch s s.exact 0 k [gaps,outside,gaps,outside] (site [s.old,s.new] (0,0))

theorem span_iff (s : Task) (gaps outside k : Nat) :
    fresh (span s gaps outside k) < fresh (claude s k) ↔
      2*(gaps+outside) < k*size s.exact + (k+1)*(2*s.unique) := by
  rw [span, batch_sum, baseline, allowance]
  simp only [site, emit, List.sum_cons, List.sum_nil, Nat.mul_add,
    Nat.succ_mul k (size s.exact)]
  have hz : ∀ a, size (0+a,0) = a := by simp [size]
  simp only [hz, Nat.mul_add, Nat.mul_zero]
  omega

def whole (s : Task) (f : Turn) (unchanged k : Nat) :=
  batch s f 0 k [unchanged] (site [s.new] (0,0))

theorem whole_iff (s : Task) (f : Turn) (unchanged k : Nat) :
    fresh (whole s f unchanged k) < fresh (claude s k) ↔
      size f + unchanged < (k+1)*(allowance s+s.old) := by
  rw [whole, batch_sum, baseline]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add,
    Nat.mul_zero]
  omega

/-- One rule, not one payload per match. The q copied tokens on each
side are supplied by captures rather than transmitted in the template.
No subtraction in the cost comparison or assumption of a free template. -/
def rule (s : Task) (f : Turn) (syntaxCost context q : Nat) :=
  [s.read, emit f [syntaxCost,context,s.old-q,s.new-q]]

theorem rule_iff (s : Task) (f : Turn) (syntaxCost context q k : Nat)
    (ho : q ≤ s.old) (hn : q ≤ s.new) :
    fresh (rule s f syntaxCost context q) < fresh (claude s k) ↔
      size f + syntaxCost + context <
        (k+1)*allowance s + k*(s.old+s.new) + 2*q := by
  rw [baseline]
  simp only [rule, fresh, List.map_cons, List.map_nil, List.sum_cons, List.sum_nil,
    emit, size, Nat.mul_add, Nat.succ_mul k s.old, Nat.succ_mul k s.new]
  omega

theorem replace_all_iff (s : Task) (flag k : Nat) :
    fresh (rule s s.exact flag 0 0) < fresh (claude s k) ↔
      flag < k*(size s.exact+s.old+s.new) + (k+1)*(2*s.unique) := by
  rw [rule_iff s s.exact flag 0 0 k (by omega) (by omega), allowance]
  simp only [Nat.mul_add, Nat.succ_mul k (size s.exact)]
  omega

end H32.Fields
