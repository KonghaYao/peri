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

/-! The price of each complete block is fixed independently of its neighbours.
Quantification is over all such meters, without fitting a tokenizer. -/
namespace H32.Meter

variable {α : Type} [DecidableEq α]

def total (meter : α → Nat) (xs : List α) := (xs.map meter).sum

omit [DecidableEq α] in
private theorem extract (meter : α → Nat) (a : α) (s t : List α) :
    total meter (s ++ a :: t) = meter a + total meter (s ++ t) := by
  induction s with
  | nil => simp [total]
  | cons x s ih =>
    simp only [total, List.cons_append, List.map_cons, List.sum_cons] at *
    omega

/-- Pair each occurrence on the left with a distinct occurrence on the right. -/
theorem monotone (xs ys : List α) (h : ∀ a, xs.count a ≤ ys.count a)
    (meter : α → Nat) : total meter xs ≤ total meter ys := by
  induction xs generalizing ys with
  | nil => simp [total]
  | cons x xs ih =>
    have present : x ∈ ys := by
      apply List.count_pos_iff.mp
      have hx := h x
      rw [List.count_cons_self] at hx
      omega
    obtain ⟨s,t,rfl⟩ := List.mem_iff_append.mp present
    rw [extract]
    apply Nat.add_le_add_left (ih (s ++ t) ?_) (meter x)
    intro a
    specialize h a
    simp only [List.count_append, List.count_cons] at *
    omega

/-- A strictly positive price with a premium for one distinguished block. -/
def tilt (a : α) (k : Nat) (x : α) := 1 + if x = a then k else 0

theorem tilt_total (a : α) (k : Nat) (xs : List α) :
    total (tilt a k) xs = xs.length + xs.count a * k := by
  induction xs with
  | nil => simp [total]
  | cons x xs ih =>
    by_cases h : x = a
    · subst x
      simp only [total, List.map_cons, List.sum_cons, List.length_cons,
        List.count_cons_self, Nat.succ_mul, tilt, ↓reduceIte] at *
      omega
    · simp only [total, List.map_cons, List.sum_cons, List.length_cons,
        List.count_cons_of_ne h, tilt, if_neg h] at *
      omega

/-- A single excess occurrence suffices, irrespective of the total lengths. -/
theorem witness (xs ys : List α) (a : α) (extra : xs.count a < ys.count a) :
    ∃ meter : α → Nat, (∀ b, 0 < meter b) ∧ total meter xs < total meter ys := by
  refine ⟨tilt a (xs.length + 1), fun b => by unfold tilt; omega, ?_⟩
  rw [tilt_total, tilt_total]
  have bound := Nat.mul_le_mul_right (xs.length + 1) (Nat.succ_le_of_lt extra)
  rw [Nat.succ_mul] at bound
  omega

theorem positive_iff (xs ys : List α) :
    (∀ meter : α → Nat, (∀ b, 0 < meter b) → total meter xs ≤ total meter ys) ↔
      ∀ a, xs.count a ≤ ys.count a := by
  constructor
  · intro h a
    apply Nat.not_lt.mp
    intro more
    obtain ⟨meter, pos, lt⟩ := witness ys xs a more
    exact Nat.not_lt.mpr (h meter pos) lt
  · exact fun h meter _ => monotone xs ys h meter

theorem universal_iff (xs ys : List α) :
    (∀ meter : α → Nat, (xs.map meter).sum ≤ (ys.map meter).sum) ↔
      ∀ a, xs.count a ≤ ys.count a := by
  constructor
  · exact fun h => (positive_iff xs ys).mp (fun meter _ => h meter)
  · exact fun h => monotone xs ys h

theorem reversal (xs ys : List α) (a b : α)
    (extraX : ys.count a < xs.count a) (extraY : xs.count b < ys.count b) :
    ∃ m n : α → Nat, (∀ c, 0 < m c) ∧ (∀ c, 0 < n c) ∧
      total m xs < total m ys ∧ total n ys < total n xs := by
  obtain ⟨m, pm, hm⟩ := witness xs ys b extraY
  obtain ⟨n, pn, hn⟩ := witness ys xs a extraX
  exact ⟨m,n,pm,pn,hm,hn⟩

def blocks (xs : List (α × α)) := xs.flatMap fun x => [x.1, x.2]

def turns (meter : α → Nat) (xs : List (α × α)) : List Tokens.Turn :=
  xs.map fun x => (meter x.1, meter x.2)

omit [DecidableEq α] in
theorem fresh_blocks (meter : α → Nat) (xs : List (α × α)) :
    Tokens.fresh (turns meter xs) = total meter (blocks xs) := by
  induction xs with
  | nil => rfl
  | cons x xs ih =>
    simp only [turns, Tokens.fresh, Tokens.size, List.map_cons, List.sum_cons,
      blocks, total, List.flatMap_cons, List.cons_append, List.nil_append] at *
    omega

theorem fresh_iff (xs ys : List (α × α)) :
    (∀ meter : α → Nat, Tokens.fresh (turns meter xs) ≤ Tokens.fresh (turns meter ys)) ↔
      ∀ a, (blocks xs).count a ≤ (blocks ys).count a := by
  simp only [fresh_blocks, total]
  exact universal_iff _ _

/-- Multiplicities in full history, grouped by turn of origin. The actual
arrival order is irrelevant only after fixing an additive block meter. -/
def exposures : List (α × α) → List (α × α)
  | [] => []
  | x :: xs => List.replicate (xs.length + 1) x ++ exposures xs

omit [DecidableEq α] in
theorem history (meter : α → Nat) (xs : List (α × α)) :
    Tokens.input (turns meter xs) = Tokens.fresh (turns meter (exposures xs)) := by
  induction xs with
  | nil => rfl
  | cons x xs ih =>
    simp only [turns, exposures, List.map_cons, Tokens.cons, List.length_map,
      List.map_append, List.map_replicate, Tokens.fresh_append] at *
    rw [ih]
    simp only [Tokens.fresh, List.map_replicate, List.sum_replicate_nat]

theorem input_iff (xs ys : List (α × α)) :
    (∀ meter : α → Nat, Tokens.input (turns meter xs) ≤ Tokens.input (turns meter ys)) ↔
      ∀ a, (blocks (exposures xs)).count a ≤ (blocks (exposures ys)).count a := by
  simp only [history]
  exact fresh_iff _ _

omit [DecidableEq α] in
/-- The first write is identical. Reading changes the second request but
both successful writes still receive the same acknowledgement. -/
theorem read_changes_write (meter : α → Nat) (w w' ok query reply : α) :
    let x := turns meter [(w,ok), (w,ok)]
    let y := turns meter [(w,ok), (query,reply), (w',ok)]
    (Tokens.fresh y < Tokens.fresh x ↔ meter query + meter reply + meter w' < meter w) ∧
    Tokens.input y = Tokens.input x + 2 * (meter query + meter reply) +
      meter w' + meter ok := by
  simp only [turns, List.map_cons, List.map_nil, Tokens.cons, List.length_cons,
    List.length_nil, Tokens.fresh, List.sum_cons, List.sum_nil, Tokens.size]
  omega

end H32.Meter

/-! The sum of fields may differ from the length of the complete message.
Only the given error bounds constrain lengths. The two plans may vary independently. -/
namespace H32.Residual

def Fits (s ε actual : Nat) : Prop :=
  actual ≤ s + ε ∧ s ≤ actual + ε

theorem endpoints (s ε : Nat) : Fits s ε (s + ε) ∧ Fits s ε (s - ε) := by
  unfold Fits
  omega

/-- The worst allowed pair is realizable in the interval model, even when
the lower endpoint is clipped at zero. -/
theorem strict_iff (x c ex ec : Nat) :
    (∀ a b, Fits x ex a → Fits c ec b → a < b) ↔ x + ex + ec < c := by
  constructor
  · intro h
    have := h _ _ (endpoints x ex).1 (endpoints c ec).2
    omega
  · intro h a b ha hb
    unfold Fits at *
    omega

theorem weak_iff (x c ex ec : Nat) :
    (∀ a b, Fits x ex a → Fits c ec b → a ≤ b) ↔ x + ex = 0 ∨ x + ex + ec ≤ c := by
  constructor
  · intro h
    have := h _ _ (endpoints x ex).1 (endpoints c ec).2
    omega
  · intro h a b ha hb
    unfold Fits at *
    omega

theorem tie_iff (x c ex ec : Nat) :
    (∃ a, Fits x ex a ∧ Fits c ec a) ↔ x ≤ c + ex + ec ∧ c ≤ x + ex + ec := by
  unfold Fits
  constructor
  · rintro ⟨a, ha, hb⟩
    omega
  · intro h
    exact ⟨min (x + ex) (c + ec), by omega⟩

theorem boundary (x c ex ec : Nat) (eq : x + ex + ec = c) :
    (∀ a b, Fits x ex a → Fits c ec b → a ≤ b) ∧
      Fits x ex (x + ex) ∧ Fits c ec (x + ex) := by
  exact ⟨(weak_iff ..).2 (Or.inr (by omega)), (endpoints x ex).1, by unfold Fits; omega⟩

theorem add {x y ex ey a b : Nat} (h : Fits x ex a) (k : Fits y ey b) :
    Fits (x+y) (ex+ey) (a+b) := by
  unfold Fits at *
  omega

theorem scale {x e a : Nat} (n : Nat) (h : Fits x e a) : Fits (n*x) (n*e) (n*a) := by
  unfold Fits
  simp only [← Nat.mul_add]
  exact ⟨Nat.mul_le_mul_left n h.1, Nat.mul_le_mul_left n h.2⟩

structure Observation where
  fields : Tokens.Turn
  error : Tokens.Turn
  message : Tokens.Turn
  request : Fits fields.1 error.1 message.1
  response : Fits fields.2 error.2 message.2

/-- Apply the same ledger to the two error allowances. Earlier messages
count repeatedly for full-history input and only once for fresh content. -/
theorem totals (xs : List Observation) :
    Fits (Tokens.fresh (xs.map Observation.fields)) (Tokens.fresh (xs.map Observation.error))
      (Tokens.fresh (xs.map Observation.message)) ∧
    Fits (Tokens.input (xs.map Observation.fields)) (Tokens.input (xs.map Observation.error))
      (Tokens.input (xs.map Observation.message)) := by
  induction xs with
  | nil => exact ⟨⟨Nat.le_refl _, Nat.le_refl _⟩, ⟨Nat.le_refl _, Nat.le_refl _⟩⟩
  | cons x xs ih =>
    have h : Fits (Tokens.size x.fields) (Tokens.size x.error) (Tokens.size x.message) :=
      add x.request x.response
    simp only [List.map_cons, Tokens.cons, List.length_map]
    exact ⟨add h ih.1, add (scale (xs.length+1) h) ih.2⟩

end H32.Residual

/-! Comparison of complete exchanges. No assumption about additivity of
a token count *within* a message. A round has one action and its reply.
The before and after traces are identical for the two accepted plans. -/
namespace H32.Protocols

open Tokens

/-- One initial read, then all writes for the task, inside a conversation. -/
def path (prior after : List Turn) (r : Turn) (ws : List Turn) :=
  (prior ++ r :: ws) ++ after

/-- Extra information on the initial read. The parameter is a net difference
between complete turns, never the isolated length of a text fragment. -/
def marked (r : Turn) (d : Nat) : Turn := (r.1, r.2 + d)

theorem marked_size (r : Turn) (d : Nat) : size (marked r d) = size r + d := by
  simp only [size, marked, Nat.add_assoc]

theorem volume (prior after : List Turn) (r : Turn) (ws : List Turn) :
    fresh (path prior after r ws) =
      fresh prior + (size r + fresh ws) + fresh after := by
  rw [path, fresh_append, fresh_append]
  rfl

/-- Each extra write reads the existing history again. Each subsequent
round reads all the new material, even when the final files agree. -/
theorem history (prior after : List Turn) (r : Turn) (ws : List Turn) :
    input (path prior after r ws) =
      input prior + after.length * fresh prior + input after +
      (ws.length+1) * (fresh prior + size r) + input ws +
      after.length * (size r + fresh ws) := by
  rw [path, Tokens.append, Tokens.append, fresh_append, Tokens.cons]
  have h : fresh (r :: ws) = size r + fresh ws := rfl
  simp only [h, List.length_cons, Nat.mul_add]
  omega

/-- Extra tag on Read versus savings in a single combined write. -/
theorem batch_fresh (prior after : List Turn) (r b : Turn) (d : Nat) (ws : List Turn) :
    fresh (path prior after (marked r d) [b]) < fresh (path prior after r ws) ↔
      d + size b < fresh ws := by
  rw [volume, volume, marked_size]
  simp only [fresh, List.map_cons, List.map_nil, List.sum_cons, List.sum_nil]
  omega

private theorem singleton (b : Turn) : fresh [b] = size b ∧ input [b] = size b := by
  simp [fresh, input, requests]

/-- The combined call may omit no payload at all and still win on
history. The part of the read surcharge visible to later turns matters. -/
theorem batch_input (prior after : List Turn) (r b : Turn) (d k : Nat) (ws : List Turn)
    (len : ws.length = k+1) :
    input (path prior after (marked r d) [b]) < input (path prior after r ws) ↔
      (after.length+2)*d + (after.length+1)*size b <
      k*(fresh prior + size r) + input ws + after.length*fresh ws := by
  rw [history, history, len, marked_size, (singleton b).1, (singleton b).2]
  simp only [List.length_cons, List.length_nil, Nat.add_mul, Nat.mul_add,
    Nat.one_mul, Nat.zero_mul, Nat.two_mul]
  omega

/-- Same initial read. A larger combined request can save history, up to
an exact limit. New tokens and repeated tokens have different effects. -/
theorem larger_batch (prior after : List Turn) (r b : Turn) (e k : Nat) (ws : List Turn)
    (len : ws.length = k+1) (extra : size b = fresh ws + e) :
    input (path prior after r [b]) < input (path prior after r ws) ↔
      (after.length+1)*e < k*(fresh prior + size r) + repeated ws := by
  have h := batch_input prior after r b 0 k ws len
  have hz : marked r 0 = r := rfl
  rw [hz, Nat.mul_zero, Nat.zero_add, extra, input_split ws] at h
  simp only [Nat.mul_add, Nat.add_mul, Nat.one_mul] at *
  omega

/-- Hashline (tagged read and a batch) and an untagged one-call patch.
For the same amount of new text, the earlier tag incurs one more input. -/
theorem two_batches (prior after : List Turn) (r h p : Turn) (d : Nat) :
    input (path prior after (marked r d) [h]) < input (path prior after r [p]) ↔
      (after.length+2)*d + (after.length+1)*size h < (after.length+1)*size p := by
  rw [batch_input prior after r h d 0 [p] rfl, (singleton p).1, (singleton p).2,
    Nat.zero_mul, Nat.add_mul after.length 1 (size p), Nat.one_mul]
  omega

/-- Complete lengths can differ in either direction. If saving on the
write exceeds the tag once but not twice, the two rankings disagree. -/
theorem early_tag_flip (prior : List Turn) (r h p : Turn) (d : Nat) :
    (fresh (path prior [] (marked r d) [h]) < fresh (path prior [] r [p]) ∧
     input (path prior [] r [p]) < input (path prior [] (marked r d) [h])) ↔
      d + size h < size p ∧ size p < 2*d + size h := by
  rw [batch_fresh, history, history, marked_size, (singleton p).1, (singleton p).2,
    (singleton h).2]
  simp only [List.length_cons, List.length_nil, Nat.zero_mul]
  omega

/-- The comparison concerns the very same final file under the two
execution orders. The one-call batch can apply its pieces in reverse
internally. A serial call pays once per resolved, displaced edit. -/
theorem resolved (left tail : Splice.Text) (first : Splice.Piece) (rest : List Splice.Piece)
    (prior after : List Turn) (r b : Turn) (d : Nat) (meter : Splice.Edit → Turn) :
    let parts := first :: rest
    let doc := left ++ Splice.render Splice.Piece.old tail parts
    let target := some (left ++ Splice.render Splice.Piece.put tail parts)
    let solo := Splice.plan Splice.Piece.put left.length parts
    let batch := (Splice.plan Splice.Piece.old left.length parts).reverse
    let ws := solo.map meter
    Splice.run doc batch = target ∧ Splice.run doc solo = target ∧
    (input (path prior after (marked r d) [b]) < input (path prior after r ws) ↔
      (after.length+2)*d + (after.length+1)*size b <
      rest.length*(fresh prior + size r) + input ws + after.length*fresh ws) := by
  intro parts doc target solo batch ws
  refine ⟨Splice.backward left tail parts, Splice.forward left tail parts, ?_⟩
  apply batch_input
  simp [ws, solo, Splice.steps, parts]

/-- Dependent writes. Only the initial read, or a read before every write.
Both paths observe every required write. No batch equivalence is assumed. -/
def once (r w : Turn) (k : Nat) := r :: List.replicate (k+1) w
def each (r w : Turn) (k : Nat) := r :: interleave w r k

theorem serial_fresh (r w : Turn) (k : Nat) :
    fresh (once r w k) = size r + (k+1)*size w ∧
    fresh (each r w k) = (k+1)*size r + (k+1)*size w := by
  have hh : fresh (each r w k) = size r + fresh (interleave w r k) := rfl
  rw [hh, fresh_interleave, Nat.succ_mul k (size r)]
  simp only [once, fresh, List.map_cons, List.sum_cons, List.map_replicate,
    List.sum_replicate_nat]
  exact ⟨True.intro, by omega⟩

theorem serial_input (r w : Turn) (k : Nat) :
    input (once r w k) = (k+2)*size r + triangle (k+1)*size w ∧
    input (each r w k) = (k+1)*(k+2)*size r + (k+1)*(k+1)*size w := by
  rw [once, each, Tokens.cons, List.length_replicate, uniform, Tokens.cons,
    Tokens.length, more_reads, uniform]
  have eq : (k+1)*(k+1) = 2*triangle k + (k+1) := by
    rw [twice, Nat.succ_mul]
  have st : triangle (k+1) = triangle k + (k+1) := rfl
  rw [eq, ← twice (k+1), st]
  simp only [Nat.mul_add, Nat.add_mul, Nat.mul_assoc, Nat.mul_two, Nat.two_mul]
  omega

/-- Compare an annotated strategy with an unannotated one.
d is its extra cost per read, g its saving per write including receipts. -/
theorem serial_flip (r h w : Turn) (d g k : Nat) (saving : size w = size h + g) :
    (fresh (once (marked r d) h k) < fresh (once r w k) ∧
     fresh (each r w k) < fresh (each (marked r d) h k)) ↔
      g < d ∧ d < (k+1)*g := by
  rw [(serial_fresh ..).1, (serial_fresh ..).1, (serial_fresh ..).2, (serial_fresh ..).2,
    saving, marked_size, Nat.mul_add (k+1) (size h), Nat.mul_add (k+1) (size r)]
  have eq := Nat.mul_lt_mul_left (a := k+1) (b := g) (c := d) (by omega)
  omega

theorem serial_history_flip (r h w : Turn) (d g k : Nat) (saving : size w = size h + g) :
    (input (once (marked r d) h k) < input (once r w k) ∧
     input (each r w k) < input (each (marked r d) h k)) ↔
      2*d < (k+1)*g ∧ (k+1)*g < (k+2)*d := by
  rw [(serial_input ..).1, (serial_input ..).1, (serial_input ..).2, (serial_input ..).2,
    saving, marked_size]
  have eq : 2 * (triangle (k+1)*g) = (k+2)*((k+1)*g) := by
    rw [← Nat.mul_assoc, twice, Nat.mul_comm (k+1) (k+2), Nat.mul_assoc]
  have h₁ : (k+2)*(2*d) < (k+2)*((k+1)*g) ↔ 2*d < (k+1)*g :=
    Nat.mul_lt_mul_left (by omega)
  rw [Nat.mul_left_comm (k+2) 2 d, ← eq] at h₁
  have h₂ : (k+1)*((k+1)*g) < (k+1)*((k+2)*d) ↔ (k+1)*g < (k+2)*d :=
    Nat.mul_lt_mul_left (by omega)
  simp only [Nat.mul_add _ (size r), Nat.mul_add _ (size h), Nat.mul_assoc]
  omega

end H32.Protocols
