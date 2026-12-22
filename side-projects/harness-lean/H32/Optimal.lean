import H32.Thresholds
import H32.Locator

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
  rw [best_iff]
  have member : ∀ i, trial b out i ∈ candidates b out :=
    fun i => List.mem_map_of_mem (covered i)
  constructor
  · rintro ⟨a,ha,hm,ok,lower⟩
    obtain ⟨i,_,rfl⟩ := List.mem_map.mp ha
    change i = m at hm
    subst i
    exact ⟨ok,fun j hj => lower _ (member j) hj⟩
  · rintro ⟨ok,lower⟩
    refine ⟨_,member m,rfl,ok,?_⟩
    intro a ha
    obtain ⟨j,_,rfl⟩ := List.mem_map.mp ha
    exact lower j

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
