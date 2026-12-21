import Init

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
