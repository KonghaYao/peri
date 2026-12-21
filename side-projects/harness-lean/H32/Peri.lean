import Init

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
