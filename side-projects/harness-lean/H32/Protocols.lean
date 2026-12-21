import H32.Tokens
import H32.Splice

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
