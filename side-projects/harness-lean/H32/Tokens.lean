import H32.Cost

/-! Each pair carries token counts, not text lengths. One model output and
one tool return per step, all history retained, then one summary request.
The tokenizer and the serialization of each segment are external inputs. -/
namespace H32.Tokens

abbrev Turn := Nat × Nat

def size (x : Turn) := x.1 + x.2

def fresh (xs : List Turn) := (xs.map size).sum

def sent (xs : List Turn) := (xs.map Prod.fst).sum

inductive Result where
  | read | write | failure
  deriving DecidableEq, Repr

structure Record where
  kind : Result
  retry : Bool
  tokens : Turn
  deriving DecidableEq, Repr

def project (xs : List Record) := xs.map Record.tokens

def returned (k : Result) (xs : List Record) :=
  (xs.map fun x => if x.kind = k then x.tokens.2 else 0).sum

def attempts (retry : Bool) (xs : List Record) :=
  (xs.map fun x => if x.retry = retry then size x.tokens else 0).sum

/-- Retry is an orthogonal label. Its tokens are already included once. -/
theorem breakdown (xs : List Record) :
    fresh (project xs) = sent (project xs) + returned .read xs +
      returned .write xs + returned .failure xs ∧
    fresh (project xs) = attempts false xs + attempts true xs := by
  induction xs with
  | nil => simp [fresh, project, sent, returned, attempts]
  | cons r xs ih =>
    rcases r with ⟨k,b,z⟩
    cases k <;> cases b <;>
      simp [fresh, project, sent, returned, attempts, size] at * <;> omega

/-- Compatibility with the additive exchange ledger when the supplied
measurements are tokens. It counts each fresh segment once. -/
theorem additive (xs : List Turn) :
    fresh xs = Cost.bill ⟨1,1,0⟩ (xs.map fun x => ⟨x.1,x.2⟩) := by
  simp [fresh, Cost.bill, Cost.charge, List.map_map, Function.comp_def, size]
  rfl

def requests (prior : Nat) : List Turn → Nat
  | [] => prior
  | x :: xs => prior + requests (prior + size x) xs

def input (xs : List Turn) := requests 0 xs

def weighted : List Turn → Nat
  | [] => 0
  | x :: xs => (xs.length + 1) * size x + weighted xs

theorem exposure (prior : Nat) (xs : List Turn) :
    requests prior xs = (xs.length + 1) * prior + weighted xs := by
  induction xs generalizing prior with
  | nil => simp [requests, weighted]
  | cons x xs ih =>
    rw [requests, ih, weighted, List.length_cons, Nat.mul_add, Nat.succ_mul (xs.length+1)]
    omega

theorem closed (xs : List Turn) : input xs = weighted xs := by
  simp [input, exposure]

theorem cons (x : Turn) (xs : List Turn) :
    input (x::xs) = (xs.length + 1) * size x + input xs := by
  rw [closed, weighted, closed]

theorem fresh_append (xs ys : List Turn) :
    fresh (xs ++ ys) = fresh xs + fresh ys := by
  rw [additive, List.map_append, Cost.append, additive xs, additive ys]

theorem append (xs ys : List Turn) :
    input (xs ++ ys) = input xs + ys.length * fresh xs + input ys := by
  induction xs with
  | nil => simp [input, requests, fresh]
  | cons x xs ih =>
    rw [List.cons_append, cons, cons, ih, List.length_append]
    simp only [fresh, List.map_cons, List.sum_cons, Nat.add_mul, Nat.mul_add, Nat.one_mul]
    omega

/-- Inserting one additional exchange leaves all other payloads fixed.
This is both the extra-read and the extra-failed-attempt identity. -/
theorem insert (xs ys : List Turn) (x : Turn) :
    input (xs ++ x :: ys) =
      input (xs ++ ys) + fresh xs + (ys.length+1) * size x := by
  rw [append, append, cons, List.length_cons, Nat.succ_mul ys.length (fresh xs)]
  omega

theorem order (xs ys : List Turn) (x y : Turn) :
    input (xs ++ x :: y :: ys) < input (xs ++ y :: x :: ys) ↔ size x < size y := by
  rw [append, append, cons, cons, cons, cons]
  simp only [List.length_cons, Nat.succ_mul]
  omega

def triangle : Nat → Nat
  | 0 => 0
  | n+1 => triangle n + (n+1)

theorem twice (n : Nat) : 2 * triangle n = n * (n+1) := by
  induction n with
  | zero => rfl
  | succ n ih =>
    rw [triangle, Nat.mul_add, ih, Nat.succ_mul n (n+1+1), Nat.mul_succ n (n+1)]
    omega

theorem uniform (w : Turn) (n : Nat) :
    input (List.replicate n w) = triangle n * size w := by
  induction n with
  | zero => simp [input, requests, triangle]
  | succ n ih =>
    rw [List.replicate_succ, cons, List.length_replicate, ih, triangle, Nat.add_mul (triangle n) (n+1)]
    omega

def interleave (w r : Turn) : Nat → List Turn
  | 0 => [w]
  | k+1 => w :: r :: interleave w r k

theorem length (w r : Turn) (k : Nat) :
    (interleave w r k).length = 2*k+1 := by
  induction k with
  | zero => rfl
  | succ k ih => simp only [interleave, List.length_cons, ih]; omega

/-- k intermediate content reads and k+1 writes. The same initial
history is paid again on every intervening model request. -/
theorem more_reads (w r : Turn) (k : Nat) :
    input (interleave w r k) =
      input (List.replicate (k+1) w) + triangle k * (size w + 2 * size r) := by
  induction k with
  | zero => simp [interleave, triangle]
  | succ k ih =>
    rw [interleave, cons, cons, List.length_cons, length, ih,
      List.replicate_succ (n := k+1), cons, List.length_replicate, triangle]
    simp only [Nat.add_mul, Nat.mul_add, Nat.one_mul, Nat.mul_assoc, Nat.mul_left_comm k 2]
    omega

theorem with_prefix (prior : List Turn) (w r : Turn) (k : Nat) :
    input (prior ++ interleave w r k) =
      input (prior ++ List.replicate (k+1) w) +
      k * fresh prior + triangle k * (size w + 2 * size r) := by
  rw [append, append, length, more_reads, List.length_replicate]
  simp only [Nat.add_mul, Nat.one_mul, Nat.mul_assoc]
  omega

theorem seen (xs : List Turn) : fresh xs ≤ input xs := by
  induction xs with
  | nil => simp [input, requests, fresh]
  | cons x xs ih =>
    rw [cons, Nat.succ_mul]
    simp only [fresh, List.map_cons, List.sum_cons] at *
    omega

/-- Only repeated history is eligible in this cache model. Prefix text,
boundary behavior and eviction are not inferred from token counts. -/
def repeated (xs : List Turn) := input xs - fresh xs

theorem input_split (xs : List Turn) :
    input xs = fresh xs + repeated xs := by
  exact (Nat.add_sub_of_le (seen xs)).symm

structure Rates where
  gen : Nat
  newInput : Nat
  cache : Nat

def price (p : Rates) (hits : Nat) (xs : List Turn) :=
  p.gen * sent xs + p.newInput * (input xs - hits) + p.cache * hits

theorem discount (p : Rates) (hits : Nat) (xs : List Turn)
    (valid : hits ≤ repeated xs) (rate : p.cache ≤ p.newInput) :
    price p hits xs + (p.newInput - p.cache) * hits = price p 0 xs := by
  have bound : hits ≤ input xs := Nat.le_trans valid (Nat.sub_le _ _)
  have le := Nat.mul_le_mul_left p.newInput bound
  have cp := Nat.mul_le_mul_right hits rate
  simp only [price, Nat.mul_sub, Nat.sub_mul, Nat.sub_zero, Nat.mul_zero]
  omega

theorem ideal (p : Rates) (xs : List Turn) :
    price p (repeated xs) xs =
      p.gen * sent xs + p.newInput * fresh xs + p.cache * repeated xs := by
  have freshInput : input xs - repeated xs = fresh xs := by
    have h := input_split xs
    omega
  rw [price, freshInput]

/-- Same number of generated tokens, equal weights for ordinary input
and output. Only the cache changes. Values are constructed, not traces. -/
theorem cache_flip :
    let a : List Turn := [(2,1),(2,1)]
    let b : List Turn := [(4,4)]
    let p : Rates := ⟨1,1,0⟩
    sent a = sent b ∧ price p 0 b < price p 0 a ∧
      price p (repeated a) a < price p (repeated b) b := by decide

/-- A read costs extra with identical subsequent actions but can cost
less than a failed attempt followed by a read and a successful retry. -/
theorem failed_attempt :
    let w : Turn := (4,1)
    let r : Turn := (2,7)
    let fail : Turn := (4,3)
    let p : Rates := ⟨1,1,0⟩
    price p 0 [w,w] < price p 0 [w,r,w] ∧
    price p 0 [w,r,w] < price p 0 [w,fail,r,w] := by decide

/-- Both continuations start from the same history. After the optional
read the two suffixes can differ in contents, retries and lengths. -/
theorem read_suffix_iff (xs ys zs : List Turn) (r : Turn) :
    (fresh (xs ++ r :: ys) < fresh (xs ++ zs) ↔
      size r + fresh ys < fresh zs) ∧
    (input (xs ++ r :: ys) < input (xs ++ zs) ↔
      (ys.length+1) * (fresh xs + size r) + input ys <
        zs.length * fresh xs + input zs) := by
  rw [fresh_append, fresh_append, append, append, cons, List.length_cons,
      Nat.mul_add (ys.length+1)]
  simp only [fresh, List.map_cons, List.sum_cons]
  omega

/-- A larger receipt is returned on every write, including the final one.
No additional model turn is created. -/
def receipts (w : Turn) (delta k : Nat) :=
  List.replicate (k+1) (w.1, w.2+delta)

theorem receipt_exposure (xs : List Turn) (w : Turn) (delta k : Nat) :
    input (xs ++ receipts w delta k) =
      input (xs ++ List.replicate (k+1) w) + triangle (k+1) * delta := by
  rw [receipts, append, append, List.length_replicate, List.length_replicate, uniform, uniform]
  simp only [size, Nat.mul_add]
  omega

theorem fresh_interleave (w r : Turn) (k : Nat) :
    fresh (interleave w r k) = (k+1) * size w + k * size r := by
  induction k with
  | zero => simp [interleave, fresh]
  | succ k ih =>
    simp only [interleave, fresh, List.map_cons, List.sum_cons, Nat.succ_mul] at *
    omega

theorem fresh_receipts_iff (xs : List Turn) (w r : Turn) (delta k : Nat) :
    fresh (xs ++ receipts w delta k) < fresh (xs ++ interleave w r k) ↔
      (k+1) * delta < k * size r := by
  rw [fresh_append, fresh_append, fresh_interleave, receipts]
  simp only [fresh, List.map_replicate, List.sum_replicate_nat, size, Nat.mul_add]
  omega

def readExtra (xs : List Turn) (w r : Turn) (k : Nat) :=
  k * fresh xs + triangle k * (size w + 2 * size r)

theorem input_receipts_iff (xs : List Turn) (w r : Turn) (delta k : Nat) :
    input (xs ++ receipts w delta k) < input (xs ++ interleave w r k) ↔
      triangle (k+1) * delta < readExtra xs w r k := by
  rw [receipt_exposure, with_prefix, readExtra]
  omega

/-- Largest per-write receipt increment for which total history input is
no greater. This uses weak comparison, including zero and exact ties. -/
theorem receipt_ceiling (xs : List Turn) (w r : Turn) (delta k : Nat) :
    input (xs ++ receipts w delta k) ≤ input (xs ++ interleave w r k) ↔
      delta ≤ readExtra xs w r k / triangle (k+1) := by
  have positive : 0 < triangle (k+1) := by rw [triangle]; omega
  rw [receipt_exposure, with_prefix, Nat.le_div_iff_mul_le positive,
      Nat.mul_comm delta, readExtra]
  omega

/-- For any positive number of gaps, if the extra receipt alone is as
long as the entire read exchange, it sends more fresh tokens. Yet for at
least four writes and positive read size it incurs strictly less history
input, independently of the prefix and write sizes. -/
theorem reversal (xs : List Turn) (w r : Turn) (k : Nat)
    (gaps : 3 ≤ k) (nonempty : 0 < size r) :
    fresh (xs ++ interleave w r k) < fresh (xs ++ receipts w (size r) k) ∧
    input (xs ++ receipts w (size r) k) < input (xs ++ interleave w r k) := by
  constructor
  · rw [fresh_append, fresh_append, fresh_interleave, receipts]
    simp only [fresh, List.map_replicate, List.sum_replicate_nat, size, Nat.mul_add,
      Nat.succ_mul] at *
    omega
  · rw [input_receipts_iff, readExtra]
    have many : triangle (k+1) < 2 * triangle k := by
      have lower := Nat.mul_le_mul_right (k+1) gaps
      have eq := twice k
      rw [triangle]
      omega
    have bound := Nat.mul_lt_mul_of_pos_right many nonempty
    rw [Nat.mul_comm 2 (triangle k), Nat.mul_assoc] at bound
    rw [Nat.mul_add (triangle k)]
    omega

end H32.Tokens
