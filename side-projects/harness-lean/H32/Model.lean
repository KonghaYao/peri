import Init

/-! The method vocabulary is independent of pricing. Keep its original namespace. -/
namespace H32.Optimal

inductive Method where
  | claude | peri | replaceAll | span | codex | row | snapshot
  | aider | git | lsp | whole | regex | ast | sloppy | batchExact
  deriving Repr, DecidableEq

def methods : List Method :=
  [.claude, .peri, .replaceAll, .span, .codex, .row, .snapshot,
   .aider, .git, .lsp, .whole, .regex, .ast, .sloppy, .batchExact]

theorem covered (m : Method) : m ∈ methods := by cases m <;> decide

end H32.Optimal

/-! Common one-row replacement language. Atoms denote equal complete
lines, not stable node IDs. Only the exact tier of a context patch. -/
namespace H32.Locator

abbrev Doc := List Nat

def hit (x ctx : Doc) (start old i : Nat) : Bool :=
  decide (start + ctx.length ≤ i ∧ (x.take i).drop (i - ctx.length) = ctx ∧ x[i]? = some old)

def candidates (x ctx : Doc) (start old : Nat) :=
  (List.range x.length).filter (hit x ctx start old)

def first (x ctx : Doc) (start old : Nat) :=
  (candidates x ctx start old).head?

def unique (x ctx : Doc) (old : Nat) : Option Nat :=
  match candidates x ctx 0 old with
  | [i] => some i
  | _ => none

def position (x : Doc) (i : Nat) := if i < x.length then some i else none

/-- Snapshot compares the resolved base, not just a short tag. -/
def row (tag : Nat → Nat) (x : Doc) (i label : Nat) : Option Nat :=
  if x[i]?.map tag = some label then some i else none

def snapshot (base x : Doc) (i : Nat) :=
  if base = x then position x i else none

def put (x : Doc) (picked : Option Nat) (v : Nat) : Option Doc :=
  picked.map (fun i => x.set i v)

theorem candidate_iff (x ctx : Doc) (start old i : Nat) :
    i ∈ candidates x ctx start old ↔
      start + ctx.length ≤ i ∧ (x.take i).drop (i-ctx.length) = ctx ∧ x[i]? = some old := by
  simp only [candidates, List.mem_filter, List.mem_range, hit, decide_eq_true_eq]
  refine ⟨fun h => h.2, fun h => ⟨?_, h⟩⟩
  exact (List.getElem?_eq_some_iff.mp h.2.2).choose

theorem ordered (x ctx : Doc) (start old : Nat) :
    (candidates x ctx start old).Pairwise (· < ·) :=
  List.pairwise_lt_range.filter _

theorem unique_iff (x ctx : Doc) (old i : Nat) :
    unique x ctx old = some i ↔
      i ∈ candidates x ctx 0 old ∧ ∀ j ∈ candidates x ctx 0 old, j = i := by
  have order := ordered x ctx 0 old
  unfold unique
  generalize candidates x ctx 0 old = xs at *
  rcases xs with _ | ⟨a, _ | ⟨b, bs⟩⟩
  · simp
  · simp [eq_comm]
  · have lt : a < b := (List.pairwise_cons.mp order).1 _ (by simp)
    constructor
    · intro h; contradiction
    · rintro ⟨_, h⟩
      have ha := h a (by simp)
      have hb := h b (by simp)
      omega

theorem first_iff (x ctx : Doc) (start old i : Nat) :
    first x ctx start old = some i ↔
      i ∈ candidates x ctx start old ∧ ∀ j ∈ candidates x ctx start old, i ≤ j := by
  have order := ordered x ctx start old
  unfold first
  generalize candidates x ctx start old = xs at *
  cases xs with
  | nil => simp
  | cons a xs =>
    have ha := (List.pairwise_cons.mp order).1
    simp only [List.head?_cons, Option.some.injEq]
    constructor
    · rintro rfl
      refine ⟨by simp, fun j hj => ?_⟩
      rcases List.mem_cons.mp hj with rfl | h
      · exact Nat.le_refl _
      · exact Nat.le_of_lt (ha j h)
    · rintro ⟨mem, h⟩
      have le := h a (by simp)
      rcases List.mem_cons.mp mem with eq | h'
      · exact eq.symm
      · have := ha i h'
        omega

/-- Success at a different position cannot count as efficiency. -/
theorem correct_iff {x : Doc} {old i v : Nat} (existsAt : x[i]? = some old)
    (changed : old ≠ v) (p : Option Nat) :
    put x p v = some (x.set i v) ↔ p = some i := by
  have lt := (List.getElem?_eq_some_iff.mp existsAt).choose
  cases p with
  | none => simp [put]
  | some j =>
    by_cases eq : j = i
    · simp [put, eq]
    · have diff : x.set j v ≠ x.set i v := by
        intro same
        have h := congrArg (fun d => d[i]?) same
        simp only [List.getElem?_set, if_neg eq, if_pos lt, if_pos rfl, existsAt, Option.some.injEq] at h
        exact changed (by simpa using h)
      simp [put, diff, eq]

theorem unique_implies_first {x ctx : Doc} {old i : Nat}
    (h : unique x ctx old = some i) : first x ctx 0 old = some i := by
  obtain ⟨mem, alone⟩ := (unique_iff ..).mp h
  exact (first_iff ..).mpr ⟨mem, fun j hj => Nat.le_of_eq (alone j hj).symm⟩

theorem fresh_agreement {x ctx : Doc} {old i v : Nat}
    (h : unique x ctx old = some i) (tag : Nat → Nat) :
    let expected := some (x.set i v)
    put x (unique x ctx old) v = expected ∧
    put x (first x ctx 0 old) v = expected ∧
    put x (row tag x i (tag old)) v = expected ∧
    put x (snapshot x x i) v = expected := by
  have actual := ((candidate_iff ..).mp ((unique_iff ..).mp h).1).2.2
  have lt := (List.getElem?_eq_some_iff.mp actual).choose
  simp [put, h, unique_implies_first h, row, actual, snapshot, position, lt]

theorem resolved_snapshot (base x : Doc) (i : Nat) :
    snapshot base x i = some i ↔ base = x ∧ i < x.length := by
  by_cases h : base = x <;> simp [snapshot, position, h]

theorem row_valid (tag : Nat → Nat) (x : Doc) (i label : Nat) :
    row tag x i label = some i ↔ ∃ a, x[i]? = some a ∧ tag a = label := by
  cases eq : x[i]? <;> simp [row, eq]

theorem duplicate_created :
    let x : Doc := [1, 2]
    let y := x.set 0 2
    unique x [] 2 = some 1 ∧ unique y [] 2 = none ∧
    put y (first y [] 0 2) 9 = some [9, 2] ∧
    put y (first y [2] 0 2) 9 = some [2, 9] ∧
    put y (row id y 1 2) 9 = some [2, 9] ∧ snapshot x y 1 = none := by decide

/-- Reading again cannot make an insufficient selector unique. -/
theorem reread_duplicate (x : Doc) (a b old : Nat) (ne : a ≠ b)
    (ha : x[a]? = some old) (hb : x[b]? = some old) : unique x [] old = none := by
  cases eq : unique x [] old with
  | none => rfl
  | some i =>
    have all := ((unique_iff ..).mp eq).2
    have ai := all a ((candidate_iff ..).mpr (by simp [ha]))
    have bi := all b ((candidate_iff ..).mpr (by simp [hb]))
    omega

theorem shifted :
    let x : Doc := [1, 2]
    let y := 3 :: x
    position y 1 = some 1 ∧ row id y 1 2 = none ∧ snapshot x y 1 = none ∧
    unique y [] 2 = some 2 ∧ first y [1] 0 2 = some 2 := by decide

/-- A duplicate before the target fools even a perfect row equality check. -/
theorem twin :
    let x : Doc := [1, 2, 3]
    let y : Doc := [1, 2, 2, 3]
    put y (row id y 1 2) 9 = some [1, 9, 2, 3] ∧
    put y (row id y 1 2) 9 ≠ some (y.set 2 9) ∧
    snapshot x y 1 = none ∧ unique y [] 2 = none := by decide

theorem context_invalidated :
    let x : Doc := [1, 2, 3]
    let y := x.set 0 7
    first x [1] 0 2 = some 1 ∧ first y [1] 0 2 = none ∧
    first y [7] 0 2 = some 1 ∧ unique y [] 2 = some 1 ∧ row id y 1 2 = some 1 := by decide

theorem unique_drift :
    let x : Doc := [1, 2]
    let y := (x.set 1 3).set 0 2
    unique x [] 2 = some 1 ∧ unique y [] 2 = some 0 ∧ first y [] 0 2 = some 0 ∧
    row id y 1 2 = none ∧ snapshot x y 1 = none := by decide

end H32.Locator

/-! A single file after locator resolution. Each natural number denotes
a complete line. Positions count lines to the left of a half-open interval.
Neither parsing nor a particular text editor is assumed. -/
namespace H32.Splice

abbrev Text := List Nat

structure Edit where
  pos : Nat
  old : Text
  put : Text
  deriving DecidableEq, Repr

/-- Reject invalid positions and stale old text, including short reads. -/
def apply? (doc : Text) (e : Edit) : Option Text :=
  if e.pos ≤ doc.length ∧ (doc.drop e.pos).take e.old.length = e.old then
    some (doc.take e.pos ++ e.put ++ (doc.drop e.pos).drop e.old.length)
  else none

def run (doc : Text) : List Edit → Option Text
  | [] => some doc
  | e :: es => (apply? doc e).bind (fun t => run t es)

theorem replace (left old put right : Text) :
    apply? (left ++ old ++ right) ⟨left.length, old, put⟩ = some (left ++ put ++ right) := by
  simp [apply?, List.append_assoc]

theorem run_append (doc : Text) (xs ys : List Edit) :
    run doc (xs ++ ys) = (run doc xs).bind (fun t => run t ys) := by
  induction xs generalizing doc with
  | nil => rfl
  | cons x xs ih =>
    simp only [List.cons_append, run]
    cases apply? doc x <;> simp [ih]

/-- A partition of one original file: each piece gives the unchanged gap
before the next target, that target, and the intended replacement. Empty
targets allow insertion. Equal positions respect the given output order. -/
structure Piece where
  gap : Text
  old : Text
  put : Text
  deriving DecidableEq, Repr

def render (pick : Piece → Text) (tail : Text) : List Piece → Text
  | [] => tail
  | x :: xs => x.gap ++ pick x ++ render pick tail xs

/-- With pick=old, all addresses are in the initial snapshot. With
pick=put, each address accounts for all replacements already made. -/
def plan (pick : Piece → Text) (base : Nat) : List Piece → List Edit
  | [] => []
  | x :: xs =>
    ⟨base + x.gap.length, x.old, x.put⟩ ::
      plan pick (base + x.gap.length + (pick x).length) xs

theorem steps (pick : Piece → Text) (base : Nat) (xs : List Piece) :
    (plan pick base xs).length = xs.length := by
  induction xs generalizing base <;> simp [plan, *]

theorem forward (left tail : Text) (xs : List Piece) :
    run (left ++ render Piece.old tail xs) (plan Piece.put left.length xs) =
      some (left ++ render Piece.put tail xs) := by
  induction xs generalizing left with
  | nil => rfl
  | cons x xs ih =>
    have h := replace (left ++ x.gap) x.old x.put (render Piece.old tail xs)
    simp only [List.append_assoc, List.length_append] at h
    simp only [plan, render, run, List.append_assoc, h, Option.bind_some]
    simpa [List.append_assoc, Nat.add_assoc] using ih (left ++ x.gap ++ x.put)

theorem backward (left tail : Text) (xs : List Piece) :
    run (left ++ render Piece.old tail xs) (plan Piece.old left.length xs).reverse =
      some (left ++ render Piece.put tail xs) := by
  induction xs generalizing left with
  | nil => rfl
  | cons x xs ih =>
    have h := ih (left ++ x.gap ++ x.old)
    simp only [List.append_assoc, List.length_append] at h
    simp only [plan, render, List.reverse_cons, run_append, List.append_assoc, Nat.add_assoc, h]
    have r := replace (left ++ x.gap) x.old x.put (render Piece.put tail xs)
    simp only [List.append_assoc, List.length_append] at r
    simp [run, r]

theorem equivalent (left tail : Text) (xs : List Piece) :
    let doc := left ++ render Piece.old tail xs
    run doc (plan Piece.old left.length xs).reverse =
      run doc (plan Piece.put left.length xs) :=
  (backward left tail xs).trans (forward left tail xs).symm

def address (pick : Piece → Text) (base : Nat) (xs : List Piece) (x : Piece) :=
  base + (render pick [] xs).length + x.gap.length

theorem planned (pick : Piece → Text) (base : Nat) (xs : List Piece) (x : Piece)
    (ys : List Piece) :
    (plan pick base (xs ++ x :: ys))[xs.length]? =
      some ⟨address pick base xs x, x.old, x.put⟩ := by
  induction xs generalizing base with
  | nil => rfl
  | cons a xs ih =>
    simp [plan, ih, address, render, Nat.add_assoc]

def volume (pick : Piece → Text) : List Piece → Nat
  | [] => 0
  | x :: xs => (pick x).length + volume pick xs

/-- Cumulative displacement without saturating subtraction. -/
theorem shift (base : Nat) (xs : List Piece) (x : Piece) :
    address Piece.put base xs x + volume Piece.old xs =
      address Piece.old base xs x + volume Piece.put xs := by
  unfold address
  induction xs with
  | nil => rfl
  | cons a xs ih =>
    simp only [render, List.length_append, volume]
    omega

theorem unchanged_iff (base : Nat) (xs : List Piece) (x : Piece) :
    address Piece.put base xs x = address Piece.old base xs x ↔
    volume Piece.old xs = volume Piece.put xs := by
  have h := shift base xs x
  omega

theorem render_tail (pick : Piece → Text) (tail : Text) (xs : List Piece) :
    render pick tail xs = render pick [] xs ++ tail := by
  induction xs with
  | nil => rfl
  | cons x xs ih =>
    simp only [render, ih, List.append_assoc]

/-- An intermediate read at the updated address must find the exact old
fragment of the next independent edit. -/
theorem read_after_write (left tail : Text) (xs : List Piece) (x : Piece) :
    let suffix := x.gap ++ x.old ++ tail
    let before := left ++ render Piece.old suffix xs
    let after := left ++ render Piece.put suffix xs
    run before (plan Piece.put left.length xs) = some after ∧
      address Piece.put left.length xs x + x.old.length ≤ after.length ∧
      (after.drop (address Piece.put left.length xs x)).take x.old.length = x.old := by
  intro suffix before after
  refine ⟨forward _ _ _, ?_⟩
  have h : after = (left ++ render Piece.put [] xs ++ x.gap) ++ (x.old ++ tail) := by
    unfold after
    rw [render_tail Piece.put suffix]
    simp [suffix, List.append_assoc]
  rw [h]
  have pos : address Piece.put left.length xs x =
      (left ++ render Piece.put [] xs ++ x.gap).length := by simp [address, Nat.add_assoc]
  rw [pos, List.drop_left, List.take_left]
  simp only [List.length_append, and_true]
  omega

/-- A one-line insertion moves a later target. A stale position may fail,
or it can still pass an exact check on the wrong occurrence. -/
theorem shifted :
    let ins : Edit := ⟨0, [], [9]⟩
    let stale : Edit := ⟨1, [2], [7]⟩
    let moved : Edit := ⟨2, [2], [7]⟩
    run [1,2] [ins, stale] = none ∧
    run [2,2] [ins, stale] = some [9,7,2] ∧
    run [2,2] [ins, moved] = some [9,2,7] ∧
    run [2,2] [stale, ins] = some [9,2,7] := by decide

/-- Overlap can be order-sensitive even when both orders pass all checks. -/
theorem overlapping :
    let a : Edit := ⟨0, [1,2], [9,2,3]⟩
    let b : Edit := ⟨1, [2,3], [2,8]⟩
    run [1,2,3] [a,b] = some [9,2,8,3] ∧
    run [1,2,3] [b,a] = some [9,2,3,8] := by decide

/-- A write that creates a later target must precede its consumer. -/
theorem dependent :
    let producer : Edit := ⟨0, [1], [3,4]⟩
    let consumer : Edit := ⟨1, [4], [5]⟩
    run [1,2] [producer, consumer] = some [3,5,2] ∧
    run [1,2] [consumer, producer] = none := by decide

end H32.Splice

/-! Peri Edit on a readable UTF-8 file, when the sentinel guard and filesystem
allow the write. The units are bytes, not characters or model tokens. -/
namespace H32.Peri

abbrev Bytes := List Nat

/-- Left-to-right, non-overlapping matches. The nonempty pattern is c :: rest.
An inserted replacement is never rescanned within the same request. -/
def scan (c : Nat) (rest new : Bytes) : Bytes → Nat × Bytes
  | [] => (0, [])
  | x :: xs =>
    if x = c ∧ xs.take rest.length = rest then
      let r := scan c rest new (xs.drop rest.length)
      (r.1 + 1, new ++ r.2)
    else
      let r := scan c rest new xs
      (r.1, x :: r.2)
termination_by xs => xs.length
decreasing_by all_goals simp <;> omega

theorem length_eq (c : Nat) (rest new xs : Bytes) :
    let r := scan c rest new xs
    r.2.length + r.1 * (c :: rest).length = xs.length + r.1 * new.length := by
  induction xs using scan.induct c rest new with
  | case1 => simp [scan]
  | case2 x xs h ih =>
    have take := congrArg List.length h.2
    rw [List.length_take] at take
    simp only [scan, if_pos h, List.length_append, List.length_cons, Nat.add_mul, Nat.one_mul]
    simp only [List.length_cons, List.length_drop] at ih
    omega
  | case3 x xs h ih =>
    simp only [scan, if_neg h, List.length_cons]
    simp only [List.length_cons] at ih
    omega

theorem same_count (c : Nat) (rest a b xs : Bytes) :
    (scan c rest a xs).1 = (scan c rest b xs).1 := by
  induction xs using scan.induct c rest a with
  | case1 => simp [scan]
  | case2 x xs h ih => simp only [scan, if_pos h, ih]
  | case3 x xs h ih => simp only [scan, if_neg h, ih]

inductive Result where
  | empty | missing | many | commit
  deriving DecidableEq, Repr

def edit (xs : Bytes) (old new : Bytes) (all : Bool) : Result × Bytes :=
  match old with
  | [] => (.empty, xs)
  | c :: rest =>
    let r := scan c rest new xs
    if r.1 = 0 then (.missing, xs)
    else if all = false ∧ 1 < r.1 then (.many, xs)
    else (.commit, r.2)

theorem accepted (xs : Bytes) (c : Nat) (rest new : Bytes) (all : Bool) :
    let n := (scan c rest new xs).1
    (edit xs (c :: rest) new all).1 = .commit ↔ 0 < n ∧ (all = true ∨ n = 1) := by
  cases all <;> simp only [edit] <;> (repeat' split) <;> simp_all <;> omega

theorem rejected (xs old new : Bytes) (all : Bool)
    (h : (edit xs old new all).1 ≠ .commit) : (edit xs old new all).2 = xs := by
  cases old with
  | nil => rfl
  | cons c rest =>
    simp only [edit] at *
    split <;> first | rfl | split <;> first | rfl | simp_all

theorem overlap :
    scan 1 [1] [2] [1,1,1] = (1, [2,1]) ∧
    edit [1,1,1] [1,1] [2] false = (.commit, [2,1]) := by
  simp [edit, scan]

/-- After a complete read of a nonempty file, one may use the whole
snapshot as the unique context if the bytes have not changed. -/
theorem whole (xs new : Bytes) (ne : xs ≠ []) :
    edit xs xs new false = (.commit, new) := by
  cases xs with
  | nil => contradiction
  | cons c rest => simp [edit, scan]

/-- A longer old text is still substring matching, not a version check. -/
theorem whole_stale :
    edit [1,2,3] [1,2] [4] false = (.commit, [4,3]) := by simp [edit, scan]

/-- A full read is an observation of the bytes between writes. Do not treat
it as the transport format of Read, which may be paged, numbered or elided. -/
inductive Op where
  | write (old new : Bytes) (all : Bool)
  | read

structure IOCount where
  file : Bytes
  pre : Nat := 0
  post : Nat := 0
  seen : Nat := 0
  commits : Nat := 0
  deriving DecidableEq, Repr

def run (xs : Bytes) : List Op → IOCount
  | [] => {file := xs}
  | .read :: ops =>
    let r := run xs ops
    {r with seen := xs.length + r.seen}
  | .write old new all :: ops =>
    let (status, ys) := edit xs old new all
    let r := run ys ops
    {r with
      pre := (if old = [] then 0 else xs.length) + r.pre,
      post := (if status = .commit then ys.length else 0) + r.post,
      commits := (if status = .commit then 1 else 0) + r.commits}

/-- The cost of a rejected request with nonempty old text is still a full
pre-read. The total post image traffic telescopes against committed inputs. -/
def rejectedBytes (xs : Bytes) : List Op → Nat
  | [] => 0
  | .read :: ops => rejectedBytes xs ops
  | .write old new all :: ops =>
    let (status, ys) := edit xs old new all
    (if old ≠ [] ∧ status ≠ .commit then xs.length else 0) + rejectedBytes ys ops

theorem byte_ledger (xs : Bytes) (ops : List Op) :
    let r := run xs ops
    r.post + xs.length + rejectedBytes xs ops = r.pre + r.file.length := by
  induction ops generalizing xs with
  | nil => simp [run, rejectedBytes]
  | cons op ops ih =>
    cases op with
    | read => exact ih xs
    | write old new all =>
      have h := ih (edit xs old new all).2
      dsimp only [run, rejectedBytes] at *
      by_cases ok : (edit xs old new all).1 = .commit
      · have ne : old ≠ [] := by intro e; simp [edit, e] at ok
        simp [ok, ne]
        omega
      · rw [rejected _ _ _ _ ok] at h
        simp [ok, rejected _ _ _ _ ok]
        by_cases he : old = [] <;> simp [he] <;> omega

theorem stale_unique :
    let first := edit [1,2] [1,2] [2,1] false
    first = (.commit, [2,1]) ∧ edit first.2 [1] [3] false = (.commit, [2,3]) ∧
    (edit first.2 [1] [3] false).2 ≠ [3,1] := by simp [edit, scan]

theorem ambiguity :
    let first := edit [1,2] [1] [2] false
    first = (.commit, [2,2]) ∧ edit first.2 [2] [3] false = (.many, [2,2]) ∧
    edit first.2 [2] [3] true = (.commit, [3,3]) := by simp [edit, scan]

/-- ASCII b^(k+1) a^n. There is always exactly one ba boundary until
all n copies of a are replaced. -/
def block (k n : Nat) := List.replicate (k+1) 98 ++ List.replicate n 97

private theorem no_boundary (n : Nat) :
    scan 98 [97] [98,98] (List.replicate n 97) = (0, List.replicate n 97) := by
  induction n with
  | zero => simp [scan]
  | succ n ih => simp [List.replicate_succ, scan, ih]

theorem boundary (k n : Nat) :
    edit (block k (n+1)) [98,97] [98,98] false = (.commit, block (k+1) n) := by
  have hit : scan 98 [97] [98,98] (block k (n+1)) = (1, block (k+1) n) := by
    unfold block
    induction k with
    | zero => simp [List.replicate_succ, scan, no_boundary]
    | succ k ih =>
      simp only [List.replicate_succ, List.cons_append] at *
      rw [scan]
      simp [ih]
  simp [edit, hit]

private theorem all_a (n : Nat) :
    scan 97 [] [98] (List.replicate n 97) = (n, List.replicate n 98) := by
  induction n with
  | zero => simp [scan]
  | succ n ih => simp [List.replicate_succ, scan, ih]

theorem all_hit (k n : Nat) :
    edit (block k (n+1)) [97] [98] true = (.commit, block (k+(n+1)) 0) := by
  have hit (m : Nat) : scan 97 [] [98] (List.replicate m 98 ++ List.replicate (n+1) 97) =
      (n+1, List.replicate m 98 ++ List.replicate (n+1) 98) := by
    induction m with
    | zero => simpa using all_a (n+1)
    | succ m ih => rw [List.replicate_succ, List.cons_append, scan]; simp [ih, Nat.succ_add]
  simp [edit, block, hit, Nat.succ_add]

theorem block_size (k n : Nat) : (block k n).length = k+n+1 := by
  simp [block, Nat.succ_add]

def one := Op.write [98,97] [98,98] false
def many := Op.write [97] [98] true

/-- A full read, if requested, occurs strictly *between* consecutive writes. -/
def series (readback : Bool) : Nat → List Op
  | 0 => []
  | n+1 => (one :: (if readback ∧ n > 0 then [.read] else [])) ++ series readback n

theorem repeated (k n : Nat) (reads : Bool) :
    run (block k n) (series reads n) =
      ⟨block (k+n) 0, n*(k+n+1), n*(k+n+1),
        (if reads then (n-1)*(k+n+1) else 0), n⟩ := by
  induction n generalizing k with
  | zero => simp [series, run]
  | succ n ih =>
    rw [series, List.cons_append, one, run, boundary]
    dsimp only
    have next := ih (k+1)
    rw [Nat.succ_add] at next
    by_cases h : reads ∧ n > 0
    · rw [if_pos h, List.cons_append, List.nil_append, run, next]
      have pos : (n - 1).succ = n := by omega
      have add (p : Nat) : p + (n-1)*p = n*p := by
        rw [Nat.add_comm, ← Nat.succ_mul, pos]
      simp [h.1, block_size, Nat.add_mul, add, ← Nat.add_assoc, show k+1+n = k+n+1 by omega]
      omega
    · rw [if_neg h, List.nil_append, next]
      cases reads with
      | true =>
        have z : n = 0 := by simp at h; omega
        simp [z, block_size]
      | false =>
        simp [block_size, Nat.add_mul, ← Nat.add_assoc, show k+1+n = k+n+1 by omega]
        omega

theorem batched (k n : Nat) :
    run (block k (n+1)) [many] =
      ⟨block (k+(n+1)) 0, k+(n+1)+1, k+(n+1)+1, 0, 1⟩ := by
  simp [many, run, all_hit, block_size]

def traffic (r : IOCount) := r.pre + r.post + r.seen

theorem strict_saving {k n : Nat} (nontrivial : 1 < n) (reads : Bool) :
    let separate := run (block k n) (series reads n)
    let batch := run (block k n) [many]
    separate.file = batch.file ∧ traffic batch < traffic separate := by
  cases n with
  | zero => omega
  | succ n =>
    have lower := Nat.mul_lt_mul_of_pos_right nontrivial (Nat.zero_lt_succ (k+(n+1)))
    rw [Nat.one_mul] at lower
    change k+(n+1)+1 < (n+1)*(k+(n+1)+1) at lower
    simp only [repeated, batched, traffic]
    constructor
    · trivial
    · omega

end H32.Peri
