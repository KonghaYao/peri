import H07.Durable.Context

/-! Forward canonical replay, before display and model projection. Each
position is an order key (not a list index). Successful decoding is assumed.
The fuel counts successful segments, not model requests. -/
namespace H07.LongContext
open H07.Durable.Context

structure Row where
  pos : Nat
  bytes : Nat
  payload : Entry
  deriving DecidableEq, Repr

def weight (xs : List Row) := (xs.map Row.bytes).sum

/-- Once the first row has been admitted, stop before the first row
that does not fit. No skipping or cutting a body in half. -/
def moreRows : Nat → Nat → List Row → Nat
  | 0, _, _ | _ + 1, _, [] => 0
  | n + 1, b, x :: xs =>
      if x.bytes ≤ b then moreRows n (b - x.bytes) xs + 1 else 0

theorem fit (n b : Nat) (xs : List Row) :
    let k := moreRows n b xs
    k ≤ n ∧ k ≤ xs.length ∧ weight (xs.take k) ≤ b := by
  induction n generalizing b xs with
  | zero => simp [moreRows, weight]
  | succ n ih =>
    cases xs with
    | nil => simp [moreRows, weight]
    | cons x xs =>
      have h := ih (b - x.bytes) xs
      by_cases fits : x.bytes ≤ b
      · simp only [moreRows, if_pos fits, List.length_cons, List.take_succ_cons,
          weight, List.map_cons, List.sum_cons] at h ⊢
        omega
      · simp [moreRows, fits, weight]

/-- Positive limit n+1. At most n+2 candidate lengths are read. The
first row always advances, even when larger than the budget. -/
def count (n b : Nat) (x : Row) (xs : List Row) :=
  moreRows n (b - x.bytes) (xs.take (n + 1)) + 1

def hasMore (n b : Nat) (x : Row) (xs : List Row) : Bool :=
  let c := ((x :: xs).take (n + 2)).length
  !(count n b x xs == c && c ≤ n + 1)

theorem progress (n b : Nat) (x : Row) (xs : List Row) :
    let k := count n b x xs
    0 < k ∧ k ≤ n + 1 ∧ k ≤ (x :: xs).length ∧
      weight ((x :: xs).take k) ≤ max b x.bytes := by
  have h := fit n (b - x.bytes) (xs.take (n + 1))
  have bound := h.1
  have le := h.2.1
  have cost := h.2.2
  rw [List.length_take] at le
  rw [List.take_take, Nat.min_eq_left (by omega)] at cost
  simp only [count, List.length_cons, List.take_succ_cons, weight, List.map_cons,
    List.sum_cons] at cost ⊢
  omega

theorem lookahead (n b : Nat) (x : Row) (xs : List Row) :
    hasMore n b x xs = true ↔ count n b x xs < (x :: xs).length := by
  have h := progress n b x xs
  simp only [hasMore, List.length_take, Bool.not_eq_true', Bool.and_eq_false_imp,
    beq_iff_eq, decide_eq_false_iff_not]
  omega

/-- The decoded batch is the planned prefix when materialization succeeds.
Zero fuel ends an observation; it does not denote a successful empty read. -/
def segments (n b : Nat) : Nat → List Row → List (List Row)
  | 0, _ | _ + 1, [] => []
  | fuel + 1, x :: xs =>
      let k := count n b x xs
      (x :: xs).take k ::
        if hasMore n b x xs then segments n b fuel ((x :: xs).drop k) else []

theorem reassemble (n b fuel : Nat) (xs : List Row) (enough : xs.length ≤ fuel) :
    (segments n b fuel xs).flatten = xs := by
  induction fuel generalizing xs with
  | zero => simp [List.eq_nil_of_length_eq_zero (Nat.eq_zero_of_le_zero enough), segments]
  | succ fuel ih =>
    cases xs with
    | nil => rfl
    | cons x xs =>
      have h := progress n b x xs
      simp only [segments, List.flatten_cons, lookahead]
      split
      · rw [ih _ (by rw [List.length_drop]; omega), List.take_append_drop]
      · rw [List.take_of_length_le (by omega), List.flatten_nil, List.append_nil]

/-- Maximum encoded own payload per page. An unsplit inherited snapshot
and allocations made by consumers are separate quantities. -/
theorem page_bound (n b cap fuel : Nat) (xs : List Row)
    (bounded : ∀ x ∈ xs, x.bytes ≤ cap) (page : List Row)
    (member : page ∈ segments n b fuel xs) :
    0 < page.length ∧ page.length ≤ n + 1 ∧ weight page ≤ max b cap := by
  induction fuel generalizing xs with
  | zero => simp [segments] at member
  | succ fuel ih =>
    cases xs with
    | nil => simp [segments] at member
    | cons x xs =>
      simp only [segments, List.mem_cons] at member
      rcases member with eq | tail
      · subst page
        obtain ⟨pos, rows, len, cost⟩ := progress n b x xs
        rw [List.length_take, Nat.min_eq_left len]
        exact ⟨pos, rows, Nat.le_trans cost
          (Nat.max_le.mpr ⟨Nat.le_max_left _ _, Nat.le_trans (bounded x (by simp))
            (Nat.le_max_right _ _)⟩)⟩
      · split at tail
        · exact ih _ (fun r hr => bounded r (List.mem_of_mem_drop hr)) tail
        · contradiction

/-- A streaming consumer may carry arbitrary state across boundaries, e.g.
a set of pending tool-call IDs. It need not buffer all the preceding pages. -/
theorem carry {α : Type} (step : α → Row → α) (initial : α)
    (n b : Nat) (xs : List Row) :
    (segments n b xs.length xs).foldl (fun s page => page.foldl step s) initial =
    xs.foldl step initial := by
  rw [← List.foldl_flatten, reassemble n b _ _ (Nat.le_refl _)]

/-- Numeric cursor, fixed inclusive upper bound, already scoped to this thread. -/
def query (after tail : Nat) (db : List Row) :=
  db.filter fun x => decide (after < x.pos ∧ x.pos ≤ tail)

theorem remaining (done rest later : List Row) (anchor : Row) (tail : Nat)
    (ordered : (done ++ anchor :: rest).Pairwise (fun a b => a.pos < b.pos))
    (frozen : ∀ x ∈ rest, x.pos ≤ tail) (fresh : ∀ x ∈ later, tail < x.pos) :
    query anchor.pos tail (done ++ anchor :: rest ++ later) = rest := by
  obtain ⟨_, pair, lower⟩ := List.pairwise_append.mp ordered
  have hi := (List.pairwise_cons.mp pair).1
  let p := fun x : Row => decide (anchor.pos < x.pos ∧ x.pos ≤ tail)
  have early : done.filter p = [] := by
    apply List.filter_eq_nil_iff.mpr
    intro a ha
    have lt := lower a ha anchor (by simp)
    simp [p, Nat.not_lt.mpr (Nat.le_of_lt lt)]
  have late : later.filter p = [] := by
    apply List.filter_eq_nil_iff.mpr
    intro a ha
    simp [p, Nat.not_le.mpr (fresh a ha)]
  have keep : rest.filter p = rest :=
    List.filter_eq_self.mpr fun a ha => decide_eq_true ⟨hi a ha, frozen a ha⟩
  change (done ++ anchor :: rest ++ later).filter p = _
  rw [List.filter_append, List.filter_append, early, late, List.filter_cons, keep]
  simp [p]

theorem resume (done rest later : List Row) (anchor : Row) (tail n b : Nat)
    (ordered : (done ++ anchor :: rest).Pairwise (fun a b => a.pos < b.pos))
    (frozen : ∀ x ∈ rest, x.pos ≤ tail) (fresh : ∀ x ∈ later, tail < x.pos) :
    let suffix := query anchor.pos tail (done ++ anchor :: rest ++ later)
    done ++ [anchor] ++ (segments n b rest.length suffix).flatten = done ++ anchor :: rest := by
  simp only [remaining done rest later anchor tail ordered frozen fresh]
  rw [reassemble n b _ _ (Nat.le_refl _)]
  simp

/-- Inherited entries belong only to the first segment. The same snapshot
also determines what an executor cold-loads; this filters excluded entries. -/
theorem archived_and_active (s : Snapshot) (separated : Separated s) (xs : List Row)
    (same : xs.map Row.payload = s.own) (n b : Nat) (opens : List Read) :
    let decoded := (segments n b xs.length xs).flatten.map Row.payload
    s.ancestor ++ decoded = s.ancestor ++ s.own ∧
      (openings s opens).own.map Prod.fst = decoded.filter (keep s.ownFlags) := by
  simp only [reassemble n b _ _ (Nat.le_refl _), same, own_payloads s separated opens,
    activeOwn, and_self]

def record (i : Nat) : Row := ⟨i, 1, ⟨i, .message, "x"⟩⟩

/-- No fixed window covers all histories, even with unit-sized rows and no
oversized entries. Every one of these histories still admits exact replay. -/
theorem arbitrary_length (n b window extra : Nat) :
    ∃ xs : List Row, xs.length = window + extra + 1 ∧
      xs.Pairwise (fun a b => a.pos < b.pos) ∧
      (segments n b xs.length xs).flatten = xs ∧
      ∀ view : List Row, view.length ≤ window → view ≠ xs := by
  let xs := (List.range (window + extra + 1)).map record
  have len : xs.length = window + extra + 1 := by simp [xs]
  refine ⟨xs, len, List.pairwise_map.mpr List.pairwise_lt_range,
    reassemble n b _ _ (Nat.le_refl _), ?_⟩
  intro view small equal
  rw [equal, len] at small
  omega

/-- An oversized own row can exceed the target; no universal hard byte cap.
The second normal row is deferred, not discarded. -/
theorem oversized (n b : Nat) :
    let x := { record 1 with bytes := b + 1 }
    let y := record 2
    weight [x] > b ∧ segments n b 2 [x,y] = [[x],[y]] := by
  intro x y
  have c : count n b x [y] = 1 := by cases n <;> simp [count, moreRows, x, y, record] <;> omega
  have h : hasMore n b x [y] = true := (lookahead _ _ _ _).mpr (by simp [c])
  have cy : count n b y [] = 1 := by cases n <;> simp [count, moreRows]
  have hy : hasMore n b y [] = false := by
    apply Bool.eq_false_iff.mpr
    rw [ne_eq, lookahead, cy]
    simp
  constructor
  · simp [weight, x]
  · simp [segments, h, c, cy, hy]

def callPair : Row := ⟨1, 3, ⟨1, .calls, "a,b"⟩⟩
def resultA : Row := ⟨2, 1, ⟨2, .message, "a"⟩⟩
def resultB : Row := ⟨3, 1, ⟨3, .message, "b"⟩⟩

/-- An ordinary two-tool round can straddle a page boundary. -/
theorem split_tools :
    segments 1 4 3 [callPair, resultA, resultB] = [[callPair, resultA], [resultB]] := by
  decide

/-- Witness observer. A result is associated only if its tool call was
seen earlier; a real implementation may use a richer pending-call map. -/
def associate (s : List String × List String) (r : Row) : List String × List String :=
  match r.payload.kind with
  | .calls => (if r.payload.body = "a,b" then ["a", "b"] else [], s.2)
  | _ =>
    if r.payload.body ∈ s.1 then
      (s.1.erase r.payload.body, s.2 ++ [r.payload.body])
    else s

theorem reset_loses_pairing :
    let pages := segments 1 4 3 [callPair, resultA, resultB]
    let initial : List String × List String := ([], [])
    let continuous := pages.foldl (fun s page => page.foldl associate s) initial
    let reset := pages.flatMap (fun page => (page.foldl associate initial).2)
    continuous.2 = ["a", "b"] ∧ reset = ["a"] := by decide

/-- The anchor survives, but a rewind and replacement reused the numeric
tail. Even a strictly sorted second read cannot reconstruct the old bytes. -/
theorem reused_tail :
    let swap := { resultB with payload := ⟨4, .message, "replacement"⟩ }
    let db := [callPair, resultA, swap]
    query 2 3 db = [swap] ∧ [callPair, resultA] ++ query 2 3 db ≠
      [callPair, resultA, resultB] := by decide

end H07.LongContext
