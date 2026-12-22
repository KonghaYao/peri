import H32.Tokens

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

theorem patch_balance (s : Task) (f a : Turn) (c k : Nat) :
    fresh (patch s f a c k) + (k+1)*allowance s =
      fresh (claude s k) + (size f + (k+1)*(2*s.edge+c+size a)) := by
  rw [patch, batch_sum, baseline]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add,
    Nat.mul_left_comm (k+1) 2 s.edge]
  omega

theorem patch_iff (s : Task) (f a : Turn) (c k : Nat) :
    fresh (patch s f a c k) < fresh (claude s k) ↔
      size f + (k+1)*(2*s.edge+c+size a) < (k+1)*allowance s := by
  have := patch_balance s f a c k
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

theorem anchored_balance (s : Task) (f a : Turn) (labels k : Nat) :
    fresh (anchored s f a labels k) + (k+1)*(allowance s+s.old) =
      fresh (claude s k) + (labels + size f + (k+1)*(s.edge+size a)) := by
  rw [anchored, batch_sum, baseline]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add]
  omega

theorem anchored_iff (s : Task) (f a : Turn) (labels k : Nat) :
    fresh (anchored s f a labels k) < fresh (claude s k) ↔
      labels + size f + (k+1)*(s.edge+size a) < (k+1)*(allowance s+s.old) := by
  have := anchored_balance s f a labels k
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

/-! Integer boundaries, including zero saving, exact ties and costs of
rereading. The number of sites in one group is k + 1. -/
namespace H32.Thresholds

open Fields Tokens

/-- Nonpositive marginal savings cannot amortize any fixed cost.
The divisor is known positive exactly in the first conjunct. -/
theorem crossing (fixed per budget n : Nat) :
    fixed + n*per < n*budget ↔ per < budget ∧ fixed/(budget-per) < n := by
  by_cases h : per < budget
  · rw [Nat.div_lt_iff_lt_mul (by omega), Nat.mul_sub]
    omega
  · have bound := Nat.mul_le_mul_left n (Nat.le_of_not_lt h)
    omega

theorem patch_count (s : Task) (f a : Turn) (c k : Nat) :
    let m := 2*s.edge+c+size a
    fresh (patch s f a c k) < fresh (claude s k) ↔
      m < allowance s ∧ size f / (allowance s - m) < k+1 := by
  intro m
  rw [patch_iff, crossing]

theorem anchor_count (s : Task) (f a : Turn) (labels k : Nat) :
    let m := s.edge+size a
    fresh (anchored s f a labels k) < fresh (claude s k) ↔
      m < allowance s+s.old ∧ (labels+size f) / (allowance s+s.old-m) < k+1 := by
  intro m
  rw [anchored_iff, crossing]

/-- Maximum visible row count with a strict saving. No feasible reading
even at zero rows when the writing overhead already exhausts the budget. -/
theorem visible_rows (s : Task) (f a : Turn) (rate rows k : Nat) (pos : 0 < rate) :
    let room := (k+1)*(allowance s+s.old)
    let used := size f + (k+1)*(s.edge+size a)
    fresh (anchored s f a (rows*rate) k) < fresh (claude s k) ↔
      used < room ∧ rows ≤ (room-used-1)/rate := by
  intro room used
  rw [anchored_iff, Nat.le_div_iff_mul_le pos]
  unfold room used
  omega

/-- A direct comparison, without passing through Claude as a reference. -/
theorem anchor_patch (s : Task) (fh ah fp ap : Turn) (d c k : Nat) :
    fresh (anchored s fh ah d k) < fresh (patch s fp ap c k) ↔
    d + size fh + (k+1)*size ah < size fp + (k+1)*(s.old+s.edge+c+size ap) := by
  rw [anchored, patch, batch_sum, batch_sum]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add]
  omega

theorem tags (s : Task) (fh ah fs asnap : Turn) (rows rate tag k : Nat) :
    fresh (anchored s fh ah (rows*rate) k) < fresh (anchored s fs asnap tag k) ↔
      rows*rate + size fh + (k+1)*size ah < tag + size fs + (k+1)*size asnap := by
  rw [anchored, anchored, batch_sum, batch_sum]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add]
  omega

/-- Unlike the run of equal-sized groups, groups in xs can have
different lengths, e.g. a new anchor width or longer disambiguator. -/
theorem variable_sum (xs : List (List Turn)) :
    fresh xs.flatten = (xs.map fresh).sum := by
  induction xs with
  | nil => rfl
  | cons x xs ih => rw [List.flatten_cons, fresh_append, ih, List.map_cons, List.sum_cons]

/-- Repeating equal-length exchange patterns, not equal file contents.
A required read before every write is the case k=0 of every field boundary. -/
def rounds (m : Nat) (xs : List Turn) := (List.replicate m xs).flatten

theorem rounds_sum (m : Nat) (xs : List Turn) : fresh (rounds m xs) = m * fresh xs := by
  rw [rounds, variable_sum, List.map_replicate, List.sum_replicate_nat]

theorem serial_iff (m : Nat) (pos : 0 < m) (x y : List Turn) :
    fresh (rounds m x) < fresh (rounds m y) ↔ fresh x < fresh y := by
  rw [rounds_sum, rounds_sum, Nat.mul_lt_mul_left pos]

theorem serial_patch (s : Task) (f a : Turn) (c m : Nat) (pos : 0 < m) :
    fresh (rounds m (patch s f a c 0)) < fresh (rounds m (claude s 0)) ↔
      size f + 2*s.edge + c + size a < allowance s := by
  rw [serial_iff m pos, patch_iff]
  simp only [Nat.zero_add, Nat.one_mul]
  omega

theorem serial_anchor (s : Task) (f a : Turn) (d m : Nat) (pos : 0 < m) :
    fresh (rounds m (anchored s f a d 0)) < fresh (rounds m (claude s 0)) ↔
      d + size f + s.edge + size a < allowance s + s.old := by
  rw [serial_iff m pos, anchored_iff]
  simp only [Nat.zero_add, Nat.one_mul]
  omega

/-- Strictly better in one batch and strictly worse as m independent
read/write iterations. The right inequality excludes the serial tie. -/
theorem patch_flip (s : Task) (f a : Turn) (c k : Nat) :
    let b := 2*s.edge+c+size a
    (fresh (patch s f a c k) < fresh (claude s k) ∧
     fresh (rounds (k+1) (claude s 0)) < fresh (rounds (k+1) (patch s f a c 0))) ↔
    size f + (k+1)*b < (k+1)*allowance s ∧ allowance s < size f+b := by
  intro b
  rw [patch_iff, serial_iff (k+1) (by omega)]
  have h := patch_balance s f a c 0
  simp only [Nat.zero_add, Nat.one_mul] at h
  unfold b
  omega

/-- A new discriminator in both literal fields versus one copy of
additional external patch context. Diagnostics are separate from either. -/
theorem extra_context (s : Task) (f a : Turn) (c moreP moreC k : Nat)
    (px cx : List Turn) :
    fresh (patch s f a c k ++ px) + moreP <
    fresh (claude s k ++ cx) + 2*moreC ↔
      size f + (k+1)*(2*s.edge+c+size a) + fresh px + moreP <
      (k+1)*allowance s + fresh cx + 2*moreC := by
  rw [fresh_append, fresh_append]
  have := patch_balance s f a c k
  omega

/-- An early read surcharge is paid twice in a two-turn interaction,
while a marker returned by the write is only seen by the final summary. -/
theorem anchor_patch_history (s : Task) (fh ah fp ap : Turn) (d c k : Nat) :
    input (anchored s fh ah d k) < input (patch s fp ap c k) ↔
    2*d + size fh + (k+1)*size ah < size fp + (k+1)*(s.old+s.edge+c+size ap) := by
  simp only [anchored, patch, batch, Tokens.cons, List.length_cons, List.length_nil,
    Protocols.marked_size, merge, List.map_replicate, List.sum_replicate_nat]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add]
  omega

/-- Each group starts with its own read. For a dependent sequence
take k=0 at every step. Fields can change after each write. -/
structure Group where
  task : Task
  k : Nat
  frame : Turn
  marker : Turn
  context : Nat
  labels : Nat

def run (xs : List Group) (plan : Group → List Turn) :=
  (xs.map plan).flatten

def exactPlan (g : Group) := claude g.task g.k
def patchPlan (g : Group) := patch g.task g.frame g.marker g.context g.k
def anchorPlan (g : Group) := anchored g.task g.frame g.marker g.labels g.k

/-- A per-phase equality of price gaps lifts to an ordered transcript.
The premise need only hold for phases that actually occur. -/
theorem aggregate {α : Type} (xs : List α) (x y : α → List Turn) (l r : α → Nat)
    (h : ∀ g ∈ xs, fresh (x g) + r g = fresh (y g) + l g) :
    fresh (xs.map x).flatten + (xs.map r).sum =
      fresh (xs.map y).flatten + (xs.map l).sum := by
  induction xs with
  | nil => rfl
  | cons g gs ih =>
    have head := h g List.mem_cons_self
    have tail := ih (fun a ha => h a (List.mem_cons_of_mem _ ha))
    simp only [List.map_cons, List.flatten_cons, fresh_append, List.sum_cons]
    omega

private theorem cancel (xs : List Group) (x y : Group → List Turn) (l r : Group → Nat)
    (h : ∀ g, fresh (x g) + r g = fresh (y g) + l g) :
    fresh (run xs x) < fresh (run xs y) ↔ (xs.map l).sum < (xs.map r).sum := by
  unfold run
  have := aggregate xs x y l r (fun g _ => h g)
  omega

theorem variable_patch (xs : List Group) :
    fresh (run xs patchPlan) < fresh (run xs exactPlan) ↔
      (xs.map fun g => size g.frame + (g.k+1)*(2*g.task.edge+g.context+size g.marker)).sum <
      (xs.map fun g => (g.k+1)*allowance g.task).sum := by
  exact cancel _ _ _ _ _ (fun g => patch_balance g.task g.frame g.marker g.context g.k)

theorem variable_anchor (xs : List Group) :
    fresh (run xs anchorPlan) < fresh (run xs exactPlan) ↔
      (xs.map fun g => g.labels+size g.frame+(g.k+1)*(g.task.edge+size g.marker)).sum <
      (xs.map fun g => (g.k+1)*(allowance g.task+g.task.old)).sum := by
  exact cancel _ _ _ _ _ (fun g => anchored_balance g.task g.frame g.marker g.labels g.k)

/-- A family of witnesses: the header exactly consumes m+1 per-site
savings. The tie is real, one more site wins, and a serial write loses. -/
theorem tie_then_win (s : Task) (f a : Turn) (c m gain : Nat)
    (sites : 0 < m) (positive : 0 < gain)
    (unitCost : allowance s = 2*s.edge+c+size a+gain)
    (header : size f = (m+1)*gain) :
    fresh (patch s f a c m) = fresh (claude s m) ∧
    fresh (patch s f a c (m+1)) < fresh (claude s (m+1)) ∧
    fresh (rounds (m+2) (claude s 0)) < fresh (rounds (m+2) (patch s f a c 0)) := by
  have serial : 2*s.edge+c+size a+gain < size f+(2*s.edge+c+size a) := by
    have h := Nat.mul_pos sites positive
    rw [header, Nat.succ_mul m gain]
    omega
  have win : size f + (m+1+1)*(2*s.edge+c+size a) < (m+1+1)*allowance s := by
    rw [unitCost, Nat.mul_add (m+1+1) _ gain, Nat.succ_mul (m+1) gain, header]
    omega
  refine ⟨?_, (patch_flip s f a c (m+1)).mpr ⟨win, by rw [unitCost]; exact serial⟩⟩
  have h := patch_balance s f a c m
  rw [unitCost, header, Nat.mul_add (m+1) _ gain] at h
  omega

end H32.Thresholds

/-! Compare complete, named executions under one objective. The result
may have zero, one, or multiple minimizers. The field model measures
a given execution. It does not establish a client's file semantics. -/
namespace H32.Optimal

open Fields Tokens

inductive Method where
  | claude | peri | replaceAll | span | codex | row | snapshot
  | aider | git | lsp | whole | regex | ast | sloppy | batchExact
  deriving Repr, DecidableEq

def methods : List Method :=
  [.claude, .peri, .replaceAll, .span, .codex, .row, .snapshot,
   .aider, .git, .lsp, .whole, .regex, .ast, .sloppy, .batchExact]

theorem covered (m : Method) : m ∈ methods := by cases m <;> decide

/-- Fixed frames and per-site markers each separate arguments from receipts.
For a rule the marker's argument is the template syntax. Its receipt, if any,
is included once in the frame. Capture sizes are checked before ranking. -/
structure Encoding where
  frame : Turn
  mark : Turn
  context : Nat
  captured : Nat
  retained : Nat
  labels : Nat

structure Batch where
  task : Task
  extraSites : Nat
  flag : Nat
  gaps : Nat
  outside : Nat
  unchanged : Nat
  format : Method → Encoding

def encode (b : Batch) (m : Method) : List Turn :=
  let s := b.task
  let k := b.extraSites
  let x := b.format m
  match m with
  | .claude => Fields.claude s k
  | .peri => separate s x.frame x.context k
  | .replaceAll => rule s s.exact b.flag 0 0
  | .span => Fields.span s b.gaps b.outside k
  | .codex | .git => patch s x.frame x.mark x.context k
  | .row | .snapshot => anchored s x.frame x.mark x.labels k
  | .aider => paired s x.frame x.mark s.edge x.context k
  | .lsp => ranges s x.frame x.mark k
  | .whole => Fields.whole s x.frame b.unchanged k
  | .regex | .ast => rule s x.frame x.mark.1 x.context x.captured
  | .sloppy => paired s x.frame x.mark x.retained x.context k
  | .batchExact => batch s x.frame x.labels k [] (literal s x.mark x.context)

/-- Observations at exactly the required boundaries, in order. None denotes
an unavailable, rejected or otherwise inadmissible execution. For retries,
record the whole trace and all required observations of the recovered plan. -/
abbrev Images := List Locator.Doc

structure Run where
  method : Method
  observed : Option Images
  trace : List Turn

def valid (b : Batch) (m : Method) : Bool :=
  let x := b.format m
  match m with
  | .regex | .ast => decide (x.captured ≤ b.task.old ∧ x.captured ≤ b.task.new)
  | .sloppy => decide (x.retained ≤ b.task.edge)
  | _ => true

def trial (b : Batch) (out : Method → Option Images) (m : Method) : Run :=
  ⟨m, if valid b m then out m else none, encode b m⟩

def candidates (b : Batch) (out : Method → Option Images) :=
  methods.map (trial b out)

abbrev Metric := List Turn → Nat

def eligible (goal : Images) (xs : List Run) :=
  xs.filter fun a => decide (a.observed = some goal)

def winners (score : Metric) (goal : Images) (xs : List Run) :=
  let ys := eligible goal xs
  let least := (ys.map fun a => score a.trace).min?
  ys.filter fun a => decide (least = some (score a.trace))

def best (score : Metric) (goal : Images) (xs : List Run) :=
  (winners score goal xs).map Run.method

private theorem minimum_iff (z : Nat) (ns : List Nat) :
    ns.min? = some z ↔ z ∈ ns ∧ ∀ y ∈ ns, z ≤ y := by
  exact List.min?_eq_some_iff Nat.le_refl
    (by intro a b; rw [Nat.min_def]; split <;> simp)
    (fun _ _ _ => Nat.le_min)

/-- A method wins iff some one of its accepted runs meets every required
image and costs no more than every other accepted run. All ties survive. -/
theorem best_iff (score : Metric) (goal : Images) (xs : List Run) (m : Method) :
    m ∈ best score goal xs ↔
    ∃ a ∈ xs, a.method = m ∧ a.observed = some goal ∧
      ∀ b ∈ xs, b.observed = some goal → score a.trace ≤ score b.trace := by
  simp only [best, winners, List.mem_map, List.mem_filter, decide_eq_true_eq,
    minimum_iff, eligible]
  constructor
  · rintro ⟨a, ⟨⟨ha,ok⟩,_,le⟩,rfl⟩
    exact ⟨a,ha,rfl,ok,fun b hb h => le _ ⟨b,⟨hb,h⟩,rfl⟩⟩
  · rintro ⟨a,ha,rfl,ok,le⟩
    refine ⟨a,⟨⟨ha,ok⟩,⟨a,⟨ha,ok⟩,rfl⟩,?_⟩,rfl⟩
    rintro _ ⟨b,⟨hb,h⟩,rfl⟩
    exact le b hb h

theorem empty_iff (score : Metric) (goal : Images) (xs : List Run) :
    best score goal xs = [] ↔ ∀ a ∈ xs, a.observed ≠ some goal := by
  have nil : eligible goal xs = [] ↔ ∀ a ∈ xs, a.observed ≠ some goal := by
    simp [eligible, List.filter_eq_nil_iff]
  rw [← nil]
  constructor
  · intro none
    cases h : ((eligible goal xs).map fun a => score a.trace).min? with
    | none => exact List.map_eq_nil_iff.mp (List.min?_eq_none_iff.mp h)
    | some x =>
      obtain ⟨a, ha, eq⟩ := List.mem_map.mp ((minimum_iff _ _).mp h).1
      have hw : a ∈ winners score goal xs := by
        simp only [winners, List.mem_filter, decide_eq_true_eq, h, eq, ha, and_self]
      have hm := List.mem_map_of_mem (f := Run.method) hw
      change a.method ∈ best score goal xs at hm
      simp [none] at hm
  · intro h
    simp [best, winners, h]

/-- Specialize the minimum to the complete field catalog. Admissibility
and the observed images remain independent inputs to the accounting. -/
theorem catalog_iff (b : Batch) (out : Method → Option Images) (goal : Images)
    (score : Metric) (m : Method) :
    m ∈ best score goal (candidates b out) ↔
      (trial b out m).observed = some goal ∧
      ∀ j, (trial b out j).observed = some goal →
        score (encode b m) ≤ score (encode b j) := by
  simp [best_iff, candidates, List.mem_map, covered, trial]
  constructor
  · rintro ⟨_, ⟨i, rfl⟩, hm, ok, low⟩
    change i = m at hm
    subst i
    exact ⟨by simpa using ok, low⟩
  · rintro ⟨ok, low⟩
    exact ⟨_, ⟨m, rfl⟩, rfl, by simpa using ok, low⟩

/-- A successful but misdirected first hit cannot underbid two correct
requests. The expected second image is independent of the selectors. -/
def duplicate : List Run :=
  let doc := [2,2]
  let result := fun pos => (Locator.put doc pos 9).map fun d => [doc,d]
  [⟨.codex, result (Locator.first doc [] 0 2), [(1,0)]⟩,
   ⟨.claude, result (Locator.unique doc [] 2), [(1,0)]⟩,
   ⟨.codex, result (Locator.first doc [2] 0 2), [(4,1)]⟩,
   ⟨.row, result (Locator.row id doc 1 2), [(3,2)]⟩]

theorem tie_and_rejection :
    best fresh [[2,2],[2,9]] duplicate = [.codex, .row] ∧
    best fresh [[1,2],[2,9]] duplicate = [] ∧
    best fresh [[2,2],[2,9]] (duplicate.take 2) = [] := by decide

end H32.Optimal

/-! Fresh-token minimization over three plans assumed to pass the same
file checks. A constructed field profile below illustrates crossings.
Its constants are not measurements or vendor-specific rankings. -/
namespace H32.Envelope

open Tokens

structure Inputs where
  task : Fields.Task
  patchFrame : Turn
  patchMarker : Turn
  context : Nat
  anchorFrame : Turn
  anchorMarker : Turn
  labels : Nat

inductive Method where
  | literal | patch | anchor

def plan (x : Inputs) (k : Nat) : Method → List Turn
  | .literal => Fields.claude x.task k
  | .patch => Fields.patch x.task x.patchFrame x.patchMarker x.context k
  | .anchor => Fields.anchored x.task x.anchorFrame x.anchorMarker x.labels k

def Optimal (x : Inputs) (k : Nat) (m : Method) :=
  ∀ y, fresh (plan x k m) ≤ fresh (plan x k y)

/-- Only one ordinary read and the changed new text are common to all. -/
def excess (x : Inputs) (k : Nat) : Method → Nat
  | .literal => (k+1)*(size x.task.exact + 2*x.task.unique + x.task.old)
  | .patch => size x.patchFrame +
      (k+1)*(x.task.old + 2*x.task.edge + x.context + size x.patchMarker)
  | .anchor => x.labels + size x.anchorFrame +
      (k+1)*(x.task.edge + size x.anchorMarker)

theorem cost (x : Inputs) (k : Nat) (m : Method) :
    fresh (plan x k m) = size x.task.read + (k+1)*x.task.new + excess x k m := by
  cases m <;>
    simp only [plan, excess, Fields.baseline, Fields.allowance, Fields.patch, Fields.anchored,
      Fields.batch_sum, Fields.site, Fields.emit, size, List.sum_cons, List.sum_nil,
      Nat.mul_add, Nat.mul_left_comm (k+1) 2 x.task.edge] <;> omega

theorem forall_method (P : Method → Prop) :
    (∀ m, P m) ↔ P .literal ∧ P .patch ∧ P .anchor :=
  ⟨fun h => ⟨h _, h _, h _⟩, fun h m => by
    cases m
    · exact h.1
    · exact h.2.1
    · exact h.2.2⟩

/-- Ties are retained for all additive field assignments. -/
theorem regions (x : Inputs) (k : Nat) :
    let c := excess x k .literal
    let p := excess x k .patch
    let h := excess x k .anchor
    (Optimal x k .literal ↔ c ≤ p ∧ c ≤ h) ∧
    (Optimal x k .patch ↔ p ≤ c ∧ p ≤ h) ∧
    (Optimal x k .anchor ↔ h ≤ c ∧ h ≤ p) := by
  simp only [Optimal, cost, Nat.add_le_add_iff_left, forall_method]
  omega

/-- Only the indicated sums are fixed. The ordinary read and all new
payload lengths are free variables throughout this family. -/
structure Profile (x : Inputs) : Prop where
  old : x.task.old = 10
  unique : x.task.unique = 0
  edge : x.task.edge = 0
  exactSize : size x.task.exact = 12
  patchSize : size x.patchFrame = 24
  perPatch : x.context + size x.patchMarker = 4
  anchorSize : x.labels + size x.anchorFrame = 72
  perAnchor : size x.anchorMarker = 6

def sample (r : Turn) (v : Nat) : Inputs :=
  ⟨⟨r,(10,2),10,v,0,0⟩, (22,2), (2,0), 2, (10,2), (4,2), 60⟩

theorem realized (r : Turn) (v : Nat) : Profile (sample r v) :=
  ⟨rfl,rfl,rfl,rfl,rfl,rfl,rfl,rfl⟩

theorem lines (x : Inputs) (h : Profile x) (k : Nat) :
    excess x k .literal = 22*(k+1) ∧
    excess x k .patch = 24+14*(k+1) ∧
    excess x k .anchor = 72+6*(k+1) := by
  simp only [excess, h.old, h.unique, h.edge, h.exactSize, h.patchSize, h.anchorSize,
    h.perAnchor, Nat.mul_zero, Nat.zero_add, Nat.add_zero, Nat.add_assoc, h.perPatch]
  omega

theorem winners (x : Inputs) (h : Profile x) (k : Nat) :
    (Optimal x k .literal ↔ k+1 ≤ 3) ∧
    (Optimal x k .patch ↔ 3 ≤ k+1 ∧ k+1 ≤ 6) ∧
    (Optimal x k .anchor ↔ 6 ≤ k+1) := by
  obtain ⟨c,p,a⟩ := regions x k
  obtain ⟨ec,ep,ea⟩ := lines x h k
  rw [c,p,a,ec,ep,ea]
  omega

/-- Every required version has its own read and a one-site write. -/
theorem serial (x : Inputs) (h : Profile x) (m : Nat) (positive : 0 < m) :
    fresh (Thresholds.rounds m (plan x 0 .literal)) <
      fresh (Thresholds.rounds m (plan x 0 .patch)) ∧
    fresh (Thresholds.rounds m (plan x 0 .literal)) <
      fresh (Thresholds.rounds m (plan x 0 .anchor)) := by
  obtain ⟨c,p,a⟩ := lines x h 0
  simp only [Thresholds.serial_iff m positive, cost, c, p, a]
  omega

/-- The versions are observed, but a known write result lets us retain
the view. We pay the first read once and still emit one call per version.
Use the first read and the actual single-write suffix of each encoding. -/
def retained (x : Inputs) (m : Nat) (a : Method) :=
  (plan x 0 a).take 1 ++ Thresholds.rounds m ((plan x 0 a).drop 1)

/-- The split 60+12 matters when the label display is reused. -/
theorem retained_sample (r : Turn) (v m : Nat) (pos : 0 < m) :
    let x := sample r v
    let c := fresh (retained x m .literal)
    let p := fresh (retained x m .patch)
    let h := fresh (retained x m .anchor)
    c = size r + m*v + 22*m ∧ p = size r + m*v + 38*m ∧
    h = size r + m*v + 60 + 18*m ∧
    c < p ∧ (c ≤ h ↔ m ≤ 15) ∧ (h ≤ c ↔ 15 ≤ m) := by
  simp only [retained, fresh_append, Thresholds.rounds_sum]
  simp [plan, sample, Fields.claude, Fields.separate, Fields.anchored, Fields.patch,
    Fields.batch, Fields.merge, Fields.site, Fields.literal, Fields.emit,
    Protocols.marked, fresh, size, Nat.mul_add]
  omega

end H32.Envelope
