import H07.Durable.Context

/-! Prefix lengths are measured on one chosen observation at a time.
No assumption that equal message objects imply equal provider tokens. -/
namespace H07.Prefix

open H07.Durable.Context

section Sequence
variable {α : Type} [DecidableEq α]

def lcp : List α → List α → Nat
  | [], _ | _, [] => 0
  | a :: xs, b :: ys => if a = b then lcp xs ys + 1 else 0

/-- The new sequence may end inside the required prefix. -/
theorem intact (xs ys : List α) (k : Nat) (size : k ≤ xs.length) :
    k ≤ lcp xs ys ↔ ∀ i < k, xs[i]? = ys[i]? := by
  induction k generalizing xs ys with
  | zero => simp
  | succ k ih =>
    cases xs with
    | nil => simp at size
    | cons x xs =>
      cases ys with
      | nil =>
        refine iff_of_false (by simp [lcp]) ?_
        intro h
        simpa using h 0 (by omega)
      | cons y ys =>
        simp only [List.length_cons, Nat.succ_le_succ_iff] at size
        constructor
        · intro h
          have same : x = y := by
            by_cases neq : x = y
            · exact neq
            simp [lcp, neq] at h
          subst y
          simp [lcp] at h
          rintro (_ | i) lt
          · rfl
          · exact (ih xs ys size).mp h i (by omega)
        · intro h
          have same : x = y := by simpa using h 0 (by omega)
          subst y
          simp only [lcp, ↓reduceIte, Nat.succ_le_succ_iff]
          exact (ih xs ys size).mpr fun i lt => h (i+1) (by omega)

theorem broken_iff (xs ys : List α) (k : Nat) (size : k ≤ xs.length) :
    lcp xs ys < k ↔ ∃ i < k, xs[i]? ≠ ys[i]? := by
  simp [← Nat.not_le, intact xs ys k size]

theorem first_difference (xs ys : List α) (k : Nat) (size : k < xs.length)
    (before : ∀ i < k, xs[i]? = ys[i]?) (diff : xs[k]? ≠ ys[k]?) :
    lcp xs ys = k := by
  have lo := (intact xs ys k (by omega)).mpr before
  have hi := (broken_iff xs ys (k+1) size).mpr ⟨k, by omega, diff⟩
  omega

theorem common_head (p u v : List α) :
    lcp (p ++ u) (p ++ v) = p.length + lcp u v := by
  induction p with
  | nil => simp
  | cons a p ih =>
    simp [lcp, ih]
    omega

theorem exact_extension (xs ys : List α) (h : xs <+: ys) :
    lcp xs ys = xs.length := by
  obtain ⟨tail, rfl⟩ := h
  simpa [lcp] using common_head xs [] tail

end Sequence

/-- The observable row includes the committed flags, before request conversion. -/
def rows (v : View) := v.ancestor ++ v.own

theorem inherited (s : Snapshot) (updates : List Update) :
    (canonical (updates.foldl applyUpdate s)).ancestor = (canonical s).ancestor := by
  induction updates generalizing s with
  | nil => rfl
  | cons u tail ih => exact ih (applyUpdate s u)

/-- Reopening and appending whole batches of tool calls/results preserves
all earlier effective rows when earlier per-ID markings are unchanged. -/
theorem read_prefix (s : Snapshot) (updates : List Update) (earlier later : List Read)
    (hs : Separated s) (ht : Separated (updates.foldl applyUpdate s))
    (frozen : ∀ e ∈ s.own, s.ownFlags e.id = (updates.foldl applyUpdate s).ownFlags e.id) :
    rows (openings s earlier) <+: rows (openings (updates.foldl applyUpdate s) later) := by
  rw [reopen_exact s hs, reopen_exact _ ht, rows, rows, inherited]
  obtain ⟨added, grows⟩ := own_grows s updates
  let t := updates.foldl applyUpdate s
  refine ⟨region t.ownFlags added, ?_⟩
  change (_ ++ region s.ownFlags s.own) ++ _ = _ ++ region t.ownFlags t.own
  rw [region_congr s.ownFlags t.ownFlags s.own frozen, show t.own = _ from grows.symm]
  simp [region, List.filter_append, List.map_append, List.append_assoc]

/-- Ordered manifest of complete normalized fields, not a raw HTTP byte stream.
Each history row can emit zero, one or more provider-independent content blocks. -/
structure Layout where
  tools : List String
  fixedSystem : List String
  dynamicSystem : List String

def head (p : Layout) := p.tools ++ p.fixedSystem

def request (p : Layout) (emit : Entry × Flags → List String) (v : View) :=
  head p ++ (p.dynamicSystem ++ (rows v).flatMap emit)

theorem fixed_floor (p q : Layout) (emit emit' : Entry × Flags → List String) (v w : View)
    (tools : p.tools = q.tools) (system : p.fixedSystem = q.fixedSystem) :
    (head p).length ≤ lcp (request p emit v) (request q emit' w) := by
  have h : head p = head q := by simp [head, tools, system]
  rw [request, request, ← h, common_head]
  omega

theorem frozen_request (s : Snapshot) (updates : List Update) (earlier later : List Read)
    (hs : Separated s) (ht : Separated (updates.foldl applyUpdate s))
    (frozen : ∀ e ∈ s.own, s.ownFlags e.id = (updates.foldl applyUpdate s).ownFlags e.id)
    (p : Layout) (emit : Entry × Flags → List String) :
    let a := request p emit (openings s earlier)
    let b := request p emit (openings (updates.foldl applyUpdate s) later)
    lcp a b = a.length := by
  apply exact_extension
  obtain ⟨extra, grows⟩ := read_prefix s updates earlier later hs ht frozen
  refine ⟨extra.flatMap emit, ?_⟩
  simp [request, ← grows, List.flatMap_append, List.append_assoc]

/-- For cache-enabled Anthropic requests, project just role=user messages.
Every one here has a cacheable block. i is its zero-based user ordinal. -/
def mark (n i : Nat) : Bool := decide (i = 0 ∨ n ≤ i + 2)

def tagged (xs : List String) := xs.mapIdx fun i x => (x, mark xs.length i)

/-- The marker on the old penultimate user disappears as soon as another
user is appended, even with identical earlier content and immutable tools. -/
theorem marker_break (xs extra : List String) (enough : 3 ≤ xs.length)
    (more : 0 < extra.length) :
    lcp (tagged xs) (tagged (xs ++ extra)) = xs.length - 2 := by
  apply first_difference
  · simp [tagged]; omega
  · intro i hi
    have m : mark xs.length i = mark (xs.length + extra.length) i := by
      simp only [mark]
      congr 1
      apply propext
      omega
    simp only [tagged, List.getElem?_mapIdx, List.length_append,
      List.getElem?_append_left (show i < xs.length by omega), m]
  · have old : mark xs.length (xs.length - 2) = true := by simp [mark]; omega
    have new : mark (xs.length + extra.length) (xs.length - 2) = false := by
      simp [mark]; omega
    have lt : xs.length - 2 < xs.length := by omega
    simp [tagged, List.getElem?_append_left lt, List.getElem?_eq_getElem lt, old, new]

theorem untag (xs : List String) : (tagged xs).map Prod.fst = xs := by
  apply List.ext_getElem (by simp [tagged])
  intro i ha hb
  simp [tagged]

theorem content_prefix (xs extra : List String) :
    lcp ((tagged xs).map Prod.fst) ((tagged (xs ++ extra)).map Prod.fst) = xs.length := by
  rw [untag, untag]
  exact exact_extension _ _ (List.prefix_append xs extra)

/-- Block-local tokenization is sufficient. A provider that can retokenize
across fields must be checked independently. -/
theorem token_floor (encode : String → List Nat) (p u v : List String) :
    (p.flatMap encode).length ≤
      lcp ((p ++ u).flatMap encode) ((p ++ v).flatMap encode) := by
  rw [List.flatMap_append, List.flatMap_append, common_head]
  omega

/-- A synthetic tokenizer with a merge across a field boundary. -/
def mergePair : List String → List Nat
  | ["a"] => [1]
  | ["a", "b"] => [2]
  | xs => xs.map String.length

theorem token_counterexample :
    lcp ["a"] ["a", "b"] = 1 ∧
    lcp (mergePair ["a"]) (mergePair ["a", "b"]) = 0 := by decide

/-- Even identical history cannot protect a dynamic field before it. -/
theorem dynamic_change (tools fixed : List String) (v w : View)
    (emit : Entry × Flags → List String) (a b : String) (diff : a ≠ b) :
    lcp (request ⟨tools, fixed, [a]⟩ emit v) (request ⟨tools, fixed, [b]⟩ emit w)
      = tools.length + fixed.length := by
  simp [request, head, common_head, lcp, diff]

/-- Re-flagging one old message is allowed by the history update relation.
The committed row stays in place but is now absent from the prepared list. -/
theorem flag_change :
    let e : Entry := ⟨1, .message, "earlier"⟩
    let s := simple [e]
    let u : Update := ⟨[⟨2, .calls, "Read"⟩], fun id => { excluded := decide (id = 1) }⟩
    let t := applyUpdate s u
    let p : Layout := ⟨["Read", "Write"], ["fixed"], []⟩
    let emit := fun row : Entry × Flags => [row.1.body]
    t.own = s.own ++ u.appended ∧
    lcp (request p emit (openings s [])) (request p emit (openings t [])) = 3 ∧
    (request p emit (openings s [])).length = 4 := by decide

/-- Model the bridge's first pass on a single queried result ID. It scans
all assistant calls in order before the second pass converts the results. -/
abbrev Calls := List (String × String)

def resolve (calls : Calls) (id : String) (initial : Option String := none) :=
  calls.foldl (fun old c => if c.1 = id then some c.2 else old) initial

/-- A separate specification of the most recent binding in a suffix. -/
def newest (id : String) : Calls → Option String
  | [] => none
  | c :: cs => (newest id cs).or (if c.1 = id then some c.2 else none)

theorem last_name (cs : Calls) (id : String) (initial : Option String) :
    resolve cs id initial = (newest id cs).or initial := by
  induction cs generalizing initial with
  | nil => rfl
  | cons c cs ih =>
    rw [resolve, List.foldl_cons]
    change resolve cs id (if c.1 = id then some c.2 else initial) = _
    rw [ih]
    cases h : newest id cs <;> by_cases eq : c.1 = id <;> simp [newest, h, eq]

theorem name_stable_iff (cs more : Calls) (id name : String)
    (old : resolve cs id = some name) :
    resolve (cs ++ more) id = some name ↔
      newest id more = none ∨ newest id more = some name := by
  have extend : resolve (cs ++ more) id = resolve more id (resolve cs id) := by
    simp [resolve, List.foldl_append]
  rw [extend, old, last_name]
  cases newest id more <;> simp

theorem reuse_witness :
    let first : Calls := [("a", "Read"), ("b", "Edit")]
    let more : Calls := [("a", "Write")]
    resolve first "a" = some "Read" ∧ resolve (first ++ more) "a" = some "Write" ∧
    resolve (first ++ more) "b" = some "Edit" := by decide

end H07.Prefix
