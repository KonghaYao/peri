import AgentKernel.Dispatch

/-! Compare successful plans for the same file and target, after checking
that batching and location are valid. Each exchange is one tool call.
Measure UTF-8 bytes at a chosen boundary; no tokenizer or latency assumptions. -/
namespace H32.Cost

structure Exchange where
  request : Nat
  response : Nat
  deriving DecidableEq, Repr

structure Weights where
  send : Nat
  receive : Nat
  call : Nat

def bytes : Weights := ⟨1, 1, 0⟩
def calls : Weights := ⟨0, 0, 1⟩

def charge (p : Weights) (x : Exchange) :=
  p.send * x.request + p.receive * x.response + p.call

def bill (p : Weights) (xs : List Exchange) := (xs.map (charge p)).sum

theorem append (p : Weights) (xs ys : List Exchange) :
    bill p (xs ++ ys) = bill p xs + bill p ys := by
  induction xs with
  | nil => simp [bill]
  | cons a xs ih =>
    simp only [bill, List.cons_append, List.map_cons, List.sum_cons] at *
    rw [ih, Nat.add_assoc]

theorem count (xs : List Exchange) : bill calls xs = xs.length := by
  induction xs with
  | nil => rfl
  | cons a xs ih =>
    simp [bill, charge, calls] at *
    omega

/-- One measured request per ready grant in this accounting projection.
Admission does not imply a write and retries need new records. -/
theorem admitted_calls (b : AgentKernel.Dispatch.Batch)
    (obs : AgentKernel.Dispatch.Grant → Exchange) :
    bill calls ((AgentKernel.Dispatch.dispatch b).map obs) ≤ b.calls.length := by
  rw [count, List.length_map]
  simpa [AgentKernel.Dispatch.dispatch] using
    (AgentKernel.Dispatch.ready_sublist b b.calls).length_le

inductive Mode where
  | literal | line | patch
  deriving DecidableEq, Repr

/-- Only the changing bytes are common. Auxiliary text must include
all encoding overheads, e.g. JSON escapes and end-of-line markers. -/
structure Piece where
  old : Nat
  new : Nat
  surround : Nat
  anchor : Nat
  patchExtra : Nat

def aux (m : Mode) (e : Piece) : Nat :=
  match m with
  | .literal => e.old + e.surround + e.surround
  | .line => e.anchor
  | .patch => e.old + e.patchExtra

structure Codec where
  mode : Mode
  frame : Exchange

/-- One nonempty group of independent edits against a common snapshot. -/
structure Group where
  first : Piece
  rest : List Piece

def pieces (g : Group) := g.first :: g.rest

def write (c : Codec) (n : Nat) : Exchange :=
  ⟨c.frame.request + n, c.frame.response⟩

def payload (c : Codec) (e : Piece) := e.new + aux c.mode e

def encode (c : Codec) (g : Group) : List Exchange :=
  if c.mode = .literal then (pieces g).map (fun e => write c (payload c e))
  else [write c (((pieces g).map (payload c)).sum)]

def frames (m : Mode) (g : Group) :=
  if m = .literal then (pieces g).length else 1

theorem frame_count (c : Codec) (g : Group) :
    (encode c g).length = frames c.mode g := by
  unfold encode frames
  split <;> simp

private theorem solo (p : Weights) (c : Codec) (es : List Piece) :
    bill p (es.map fun e => write c (payload c e)) =
      es.length * charge p c.frame +
        p.send * ((es.map Piece.new).sum + (es.map (aux c.mode)).sum) := by
  induction es with
  | nil => simp [bill]
  | cons e es ih =>
    simp only [bill, List.map_cons, List.sum_cons, List.length_cons, Nat.succ_mul] at *
    rw [ih]
    simp only [charge, write, payload, Nat.mul_add]
    omega

private theorem payload_total (c : Codec) (es : List Piece) :
    (es.map (payload c)).sum = (es.map Piece.new).sum + (es.map (aux c.mode)).sum := by
  induction es with
  | nil => rfl
  | cons e es ih => simp [ih, payload]; omega

theorem group_bill (p : Weights) (c : Codec) (g : Group) :
    bill p (encode c g) =
      frames c.mode g * charge p c.frame +
        p.send * (((pieces g).map Piece.new).sum + ((pieces g).map (aux c.mode)).sum) := by
  unfold encode frames
  split
  · exact solo p c _
  · rw [payload_total]
    simp [bill, write, charge, Nat.mul_add]
    omega

def separate (c : Codec) (g : Group) :=
  (pieces g).map fun e => write c (payload c e)

/-- Same valid edits and frame. A larger batch might need a larger
failure replay; compare the two observed extra traces too. -/
theorem fuse_iff (p : Weights) (c : Codec) (g : Group) (h : c.mode ≠ .literal)
    (batchRetry soloRetry : List Exchange) :
    bill p (encode c g ++ batchRetry) < bill p (separate c g ++ soloRetry) ↔
    bill p batchRetry < g.rest.length * charge p c.frame + bill p soloRetry := by
  rw [append, append, group_bill, separate, solo]
  simp only [frames, if_neg h, pieces, List.length_cons, Nat.succ_mul, Nat.one_mul]
  omega

/-- Optional line labels change the response only. Other per-protocol
differences in Read or retry calls belong to the additional exchanges. -/
structure View where
  plain : Exchange
  labels : Nat

def marked (m : Mode) (v : View) : Nat := if m = .line then v.labels else 0

def read (m : Mode) (v : View) : Exchange :=
  ⟨v.plain.request, v.plain.response + marked m v⟩

def trace (c : Codec) (rs : List View) (gs : List Group) (extra : List Exchange) :=
  rs.map (read c.mode) ++ gs.flatMap (encode c) ++ extra

def common (p : Weights) (rs : List View) (gs : List Group) :=
  bill p (rs.map View.plain) +
    p.send * (gs.map fun g => ((pieces g).map Piece.new).sum).sum

def overhead (p : Weights) (c : Codec) (rs : List View) (gs : List Group)
    (extra : List Exchange) :=
  p.receive * (rs.map (marked c.mode)).sum +
  (gs.map (frames c.mode)).sum * charge p c.frame +
  p.send * (gs.map fun g => ((pieces g).map (aux c.mode)).sum).sum +
  bill p extra

private theorem read_total (p : Weights) (m : Mode) (rs : List View) :
    bill p (rs.map (read m)) =
      bill p (rs.map View.plain) + p.receive * (rs.map (marked m)).sum := by
  induction rs with
  | nil => simp [bill]
  | cons x rs ih =>
    simp only [bill, List.map_cons, List.sum_cons] at *
    rw [ih]
    simp only [charge, read, Nat.mul_add]
    omega

private theorem write_total (p : Weights) (c : Codec) (gs : List Group) :
    bill p (gs.flatMap (encode c)) =
      (gs.map (frames c.mode)).sum * charge p c.frame +
      p.send * (gs.map fun g => ((pieces g).map Piece.new).sum).sum +
      p.send * (gs.map fun g => ((pieces g).map (aux c.mode)).sum).sum := by
  induction gs with
  | nil => simp [bill]
  | cons g gs ih =>
    rw [List.flatMap_cons, append, group_bill, ih]
    simp only [List.map_cons, List.sum_cons, Nat.mul_add, Nat.add_mul]
    omega

theorem ledger (p : Weights) (c : Codec) (rs : List View) (gs : List Group)
    (extra : List Exchange) :
    bill p (trace c rs gs extra) = common p rs gs + overhead p c rs gs extra := by
  unfold trace common overhead
  rw [append, append, read_total, write_total]
  omega

theorem cheaper_iff (p : Weights) (a b : Codec) (rs : List View) (gs : List Group)
    (xs ys : List Exchange) :
    bill p (trace a rs gs xs) < bill p (trace b rs gs ys) ↔
      overhead p a rs gs xs < overhead p b rs gs ys := by
  rw [ledger, ledger, Nat.add_lt_add_iff_left]

/-- Homogeneous edit sizes, not identical targets. The first item of
each group is mandatory; reads and group counts are independent. -/
def run (c : Codec) (v : View) (e : Piece) (r g tail : Nat) (xs : List Exchange) :=
  trace c (List.replicate r v) (List.replicate g ⟨e, List.replicate tail e⟩) xs

def writes (m : Mode) (g tail : Nat) := if m = .literal then g * (tail+1) else g

theorem closed (p : Weights) (c : Codec) (v : View) (e : Piece)
    (r g tail : Nat) (xs : List Exchange) :
    bill p (run c v e r g tail xs) =
      r * charge p (read c.mode v) + writes c.mode g tail * charge p c.frame +
      p.send * (g * (tail+1) * payload c e) + bill p xs := by
  unfold run trace
  rw [append, append, write_total]
  simp only [bill, pieces, frames, List.map_replicate, List.sum_replicate_nat,
    List.length_cons, List.length_replicate, List.map_cons, List.sum_cons,
    writes, payload, Nat.mul_assoc, Nat.mul_add, Nat.add_mul, Nat.one_mul]
  split <;> simp only [Nat.mul_assoc, Nat.mul_add, Nat.add_mul, Nat.one_mul, Nat.mul_one] <;> omega

theorem call_count (c : Codec) (v : View) (e : Piece) (r g tail : Nat) (xs : List Exchange) :
    bill calls (run c v e r g tail xs) = r + writes c.mode g tail + xs.length := by
  rw [closed, count xs]
  simp [calls, charge]

/-- Repeated identical-size additive exposures. Delta is a receipt piggybacked
on a normal write response. There is no extra call for it. -/
theorem refresh_iff (p : Weights) (c : Codec) (v : View) (e : Piece)
    (k delta : Nat) (more less : List Exchange) :
    let ack : Codec := ⟨c.mode, ⟨c.frame.request, c.frame.response + delta⟩⟩
    bill p (run ack v e 1 (k+1) 0 less) <
      bill p (run c v e (k+1) (k+1) 0 more) ↔
    (k+1) * (p.receive * delta) + bill p less <
      k * charge p (read c.mode v) + bill p more := by
  intro ack
  have w (m : Mode) : writes m (k+1) 0 = k+1 := by simp [writes]
  rw [closed, closed, w]
  have fee : charge p ack.frame = charge p c.frame + p.receive * delta := by
    simp [ack, charge, Nat.mul_add]; omega
  rw [fee, Nat.mul_add]
  simp only [Nat.succ_mul, Nat.one_mul, ack, payload]
  omega

/-- The break-even point for any pair of constant-size protocols.
The extra receipt or read paid once is a separate cost. -/
theorem threshold (upA upB a b k : Nat) (up : upB ≤ upA) (gain : a < b) :
    upA + k*a < upB + k*b ↔ (upA-upB)/(b-a) < k := by
  rw [Nat.div_lt_iff_lt_mul (by omega), Nat.mul_sub]
  omega

/-- Same-size illustrative inputs. k can vary by task. A change of
batchability alone changes both the call count and the crossing point. -/
def demo (m : Mode) : Codec := ⟨m, ⟨12,8⟩⟩
def page : View := ⟨⟨10,2000⟩,250⟩
def edit : Piece := ⟨40,40,0,8,8⟩

def bulk (m : Mode) (k : Nat) := run (demo m) page edit 1 1 k []
def serial (m : Mode) (n r : Nat) := run (demo m) page edit r n 0 []

theorem crossings (k : Nat) :
    (bill bytes (bulk .patch k) < bill bytes (bulk .literal k) ↔ 2 ≤ k+1) ∧
    (bill bytes (bulk .line k) < bill bytes (bulk .literal k) ↔ 6 ≤ k+1) ∧
    (bill bytes (bulk .line k) < bill bytes (bulk .patch k) ↔ 7 ≤ k+1) := by
  simp [bulk, closed, demo, writes, charge, bytes, read, marked, page, payload, edit, aux]
  omega

theorem winners (k : Nat) :
    (k+1 = 1 → bill bytes (bulk .literal k) < bill bytes (bulk .patch k) ∧
      bill bytes (bulk .literal k) < bill bytes (bulk .line k)) ∧
    (2 ≤ k+1 → k+1 ≤ 6 → bill bytes (bulk .patch k) < bill bytes (bulk .literal k) ∧
      bill bytes (bulk .patch k) < bill bytes (bulk .line k)) ∧
    (7 ≤ k+1 → bill bytes (bulk .line k) < bill bytes (bulk .literal k) ∧
      bill bytes (bulk .line k) < bill bytes (bulk .patch k)) := by
  simp [bulk, closed, demo, writes, charge, bytes, read, marked, page, payload, edit, aux]
  omega

theorem serial_crossing (n r : Nat) :
    bill bytes (serial .line n r) < bill bytes (serial .literal n r) ↔
    250*r < 32*n := by
  simp [serial, closed, demo, writes, charge, bytes, read, marked, page, payload, edit, aux]
  omega

theorem no_best :
    ¬ ∃ m, ∀ k other, bill bytes (bulk m k) ≤ bill bytes (bulk other k) := by
  rintro ⟨m, h⟩
  cases m with
  | literal => exact (by decide : ¬ bill bytes (bulk .literal 3) ≤ bill bytes (bulk .patch 3)) (h 3 _)
  | line => exact (by decide : ¬ bill bytes (bulk .line 0) ≤ bill bytes (bulk .literal 0)) (h 0 _)
  | patch => exact (by decide : ¬ bill bytes (bulk .patch 9) ≤ bill bytes (bulk .line 9)) (h 9 _)

theorem retry_flip :
    bill bytes (bulk .line 9) < bill bytes (bulk .patch 9) ∧
    bill bytes (bulk .patch 9) < bill bytes (run (demo .line) page edit 1 1 9 [⟨90,90⟩]) := by
  decide

/-- Replace-all only applies when *every* occurrence should change.
For one common payload the flag adds d bytes to the baseline call. -/
theorem replace_all_iff (p : Weights) (x : Exchange) (d k : Nat) :
    bill p [⟨x.request+d,x.response⟩] < bill p (List.replicate (k+1) x) ↔
      p.send*d < k * charge p x := by
  simp [bill, charge, Nat.succ_mul, Nat.mul_add]
  omega

/-- Compare one complete rewrite with a successful incremental plan,
on the same starting information. The whole-file frame includes its reply. -/
theorem whole_iff (p : Weights) (f : Exchange) (unchanged added : Nat)
    (edits : List Exchange) (localExtra : Nat)
    (localBill : bill p edits = p.send * added + localExtra) :
    bill p [⟨f.request + (unchanged+added),f.response⟩] < bill p edits ↔
      charge p f + p.send * unchanged < localExtra := by
  rw [localBill]
  simp [bill, charge, Nat.mul_add]
  omega

end H32.Cost
