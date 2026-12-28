import Init

/-! Charge actual invocations after the task and protocol have been fixed.
Token fields are disjoint transmitted widths. Ticks include local execution.
A wave assumes enough workers and no within-wave wait or shared contention. -/
namespace H32.FileChange.Cost

inductive Item where
  | read (request evidence : Nat)
  | edit (frame selector old new context reply : Nat)
  | bash (frame program selector guard payload reply : Nat)
  | verify (request reply : Nat)
  | group (guards changes bitmap : Nat)
  deriving DecidableEq, Repr

def Item.tokens : Item → Nat
  | .read q e | .verify q e => q + e
  | .group g c b => g + c + b
  | .edit f s o v u r => f + s + o + v + u + r
  | .bash f p s g v r => f + p + s + g + v + r

/-- Report a retry (including a reread) as a new invocation. Each reply
is charged once whether it reports success, partial success or an error. -/
structure Charge where
  item : Item
  startup : Nat := 0
  work : Nat := 0
  retry : Bool := false
  deriving DecidableEq, Repr

def Charge.tokens (c : Charge) := c.item.tokens
def Charge.ticks (c : Charge) := c.startup + c.work

structure Total where
  tokens : Nat
  ticks : Nat
  deriving DecidableEq, Repr

def wave : List Charge → Total
  | [] => ⟨0,0⟩
  | x :: xs => ⟨x.tokens + (wave xs).tokens, max x.ticks (wave xs).ticks⟩

/-- Exposure is the total tool-description cost across the task, paid
once here. Per-call framing is already included in each Item. -/
def plan (exposure : Nat) : List (List Charge) → Total
  | [] => ⟨exposure,0⟩
  | w :: ws => ⟨(wave w).tokens + (plan exposure ws).tokens,
                 (wave w).ticks + (plan exposure ws).ticks⟩

def retryTokens (ws : List (List Charge)) :=
  (wave (ws.flatten.filter (·.retry))).tokens

theorem append (a b : List Charge) :
    wave (a ++ b) = ⟨(wave a).tokens + (wave b).tokens, max (wave a).ticks (wave b).ticks⟩ := by
  induction a with
  | nil => simp [wave]
  | cons x a ih => simp [wave,ih,Nat.add_assoc,Nat.max_assoc]

/-- Regroup only when the new schedule passes the same acceptance test. -/
theorem parallel (e : Nat) (a b : List Charge) (rest : List (List Charge)) :
    let together := plan e ((a ++ b)::rest)
    let apart := plan e (a::b::rest)
    together.tokens = apart.tokens ∧
    together.ticks + min (wave a).ticks (wave b).ticks = apart.ticks := by
  simp only [plan,append]
  omega

theorem flatten (e : Nat) (ws : List (List Charge)) :
    (plan e ws).tokens = e + (wave ws.flatten).tokens := by
  induction ws with
  | nil => simp [plan,wave]
  | cons w ws ih =>
    simp only [plan,ih,List.flatten_cons,append]
    omega

theorem attribution (e : Nat) (ws : List (List Charge)) :
    (plan e ws).tokens =
      e + (wave (ws.flatten.filter (fun c => !c.retry))).tokens + retryTokens ws := by
  rw [flatten,retryTokens]
  generalize ws.flatten = xs
  induction xs with
  | nil => simp [wave]
  | cons c xs ih =>
    cases h : c.retry <;> simp [h,wave] <;> omega

/-- A finite candidate catalogue. Acceptance may include a time budget.
Score can be tokens, ticks, or an explicitly weighted objective. -/
def best {α : Type} (ok : α → Bool) (score : α → Nat) (xs : List α) :=
  ((xs.filter ok).map score).min?

variable {α : Type}

theorem impossible (ok : α → Bool) (score : α → Nat) (xs : List α) :
    best ok score xs = none ↔ ∀ x ∈ xs, ok x = false := by
  rw [best,List.min?_eq_none_iff,List.map_eq_nil_iff,List.eq_nil_iff_forall_not_mem]
  simp

theorem optimal (ok : α → Bool) (score : α → Nat) (xs : List α) (n : Nat) :
    best ok score xs = some n ↔
      (∃ x ∈ xs, ok x = true ∧ score x = n) ∧
      ∀ x ∈ xs, ok x = true → n ≤ score x := by
  rw [best,List.min?_eq_some_iff Nat.le_refl
    (fun _ _ => by rw [Nat.min_def]; split <;> simp) (fun _ _ _ => Nat.le_min)]
  simp only [List.mem_map,List.mem_filter]
  constructor
  · rintro ⟨⟨x,⟨m,h⟩,eq⟩,lb⟩
    exact ⟨⟨x,m,h,eq⟩,fun x m h => lb _ ⟨x,⟨m,h⟩,rfl⟩⟩
  · rintro ⟨⟨x,m,h,eq⟩,lb⟩
    exact ⟨⟨x,⟨m,h⟩,eq⟩,fun _ ⟨y,⟨my,hy⟩,ey⟩ => ey ▸ lb y my hy⟩

/-- Adding candidates with the same scoring and acceptance functions
cannot lose an existing safe minimum, including when some new ones fail. -/
theorem expand (ok : α → Bool) (score : α → Nat) (xs ys : List α)
    (keep : ∀ x ∈ xs, x ∈ ys) (c : Nat) (found : best ok score xs = some c) :
    ∃ d ≤ c, best ok score ys = some d := by
  obtain ⟨x,m,h,eq⟩ := ((optimal ..).mp found).1
  cases v : best ok score ys with
  | none => exact (Bool.noConfusion (h.symm.trans ((impossible ..).mp v x (keep x m))))
  | some d => exact ⟨d,eq ▸ ((optimal ..).mp v).2 x (keep x m) h,rfl⟩

/-- Price extra exposure separately from raw plan minima. -/
theorem exposure_boundary (old better base extra : Nat) (improved : better ≤ old) :
    (base + extra + better ≤ base + old ↔ extra ≤ old - better) ∧
    (base + extra + better < base + old ↔ extra < old - better) := by omega

/-- Same old and new material. Disambiguation of width u on both
sides of a literal edit competes with the script and selector overhead. -/
theorem literal (f r o v u frame program selector reply : Nat) :
    (Item.edit f 0 o v (2*u) r).tokens < (Item.bash frame program selector o v reply).tokens ↔
      f + 2*u + r < frame + program + selector + reply := by
  simp only [Item.tokens]
  omega

/-- One generated value replaces n rows in a recognizable sequence.
Compare equal envelopes and include extra tool exposure on the script side. -/
theorem generated (e f p s g r n old new : Nat) :
    e + (Item.bash f p s g new r).tokens <
        (Item.edit f 0 (n*old) (n*new) 0 r).tokens ↔
      e + p + s + g + new < n*(old+new) := by
  simp only [Item.tokens,Nat.mul_add]
  omega

/-- At an actual stale-write boundary, compare the same successful
suffix reached by reading first or by handling a refusal and rereading.
A silent wrong write is outside this comparison. -/
theorem read_first (e q evidence f selector old new ctx err retryQ retryEvidence : Nat)
    (rest : List (List Charge)) :
    let read : Charge := {item := .read q evidence}
    let fail : Charge := {item := .edit f selector old new ctx err}
    let again : Charge := {item := .read retryQ retryEvidence, retry := true}
    (plan e ([read]::rest)).tokens < (plan e ([fail]::[again]::rest)).tokens ↔
      q + evidence < f + selector + old + new + ctx + err + retryQ + retryEvidence := by
  simp only [plan,wave,Charge.tokens,Item.tokens]
  omega

end H32.FileChange.Cost
