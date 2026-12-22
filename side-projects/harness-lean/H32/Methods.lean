import H32.Partial

/-! Executable, cost-free protocols. Each request carries its own evidence.
No method is told the expected answer, the next task or the reader's policy.
Rows are atoms. For the two search protocols we use whole-row replacements
with exact leading context. Row tags use the ideal identity encoding. -/
namespace H32.Edit

open Locator BatchCommit

structure Hunk where
  ctx : Doc
  old : Nat
  new : Nat
  deriving DecidableEq, Repr

inductive Command where
  | claude (change : Hunk)
  | codex (changes : List Hunk)
  | row (index tag value : Nat)
  | snapshot (base : Doc) (index value : Nat)
  | strict (base : Snapshot) (edits : BatchResolve.Request)
  | batch (base : Snapshot) (edits : BatchResolve.Request)
  deriving DecidableEq, Repr

/-- Project a concrete request to the existing catalog. The actual command
still distinguishes the two batch policies in all event logs. -/
def Command.method : Command → Optimal.Method
  | .claude _ => .claude
  | .codex _ => .codex
  | .row .. => .row
  | .snapshot .. => .snapshot
  | .strict .. | .batch .. => .batchExact

/-- Resolve each unmodified source interval before applying any replacement. -/
def patch (src : Doc) (cursor : Nat) : List Hunk → Option Doc
  | [] => some src
  | h :: hs => do
    let i ← first src h.ctx cursor h.old
    let rest ← patch src (i+1) hs
    return rest.set i h.new

def write (s : Snapshot) (doc : Option Doc) : Option Snapshot :=
  doc.map fun x => ⟨s.rev + 1, x⟩

/-- Private file effect. A rejected command leaves the current state untouched. -/
def execute (s : Snapshot) : Command → Option Snapshot
  | .claude h => write s (put s.doc (unique s.doc h.ctx h.old) h.new)
  | .codex [] => none
  | .codex (h :: hs) => write s (patch s.doc 0 (h :: hs))
  | .row i tag v => write s (put s.doc (row id s.doc i tag) v)
  | .snapshot base i v => write s (put s.doc (snapshot base s.doc i) v)
  | .strict base xs => publish base s (BatchResolve.prepare base.doc xs)
  | .batch base xs => Partial.publish base s xs

/-- A delivered acknowledgement reveals publication and, for partial batches,
an applied-item bitmap. A caller cannot obtain the resulting file from it. -/
structure Reply where
  wrote : Bool
  items : List Bool
  deriving DecidableEq, Repr

def reply (s : Snapshot) (q : Command) : Reply :=
  ⟨(execute s q).isSome, match q with
    | .batch base xs => Partial.receipt base s xs
    | _ => []⟩

def after (s : Snapshot) (q : Command) := (execute s q).getD s

/-- The two observations are separate: a partial commit is not a rejected call. -/
def Reply.toolError (a : Reply) := !a.wrote
def Reply.mixed (a : Reply) := a.wrote && a.items.contains false

theorem rejected (s : Snapshot) (q : Command) :
    (reply s q).toolError = true ↔ execute s q = none := by
  simp [Reply.toolError, reply]

theorem no_write {s : Snapshot} {q : Command} (err : (reply s q).toolError) :
    after s q = s := by rw [after, (rejected ..).mp err]; rfl

/-- Membership and source order, independent of the code that applies changes. -/
def Matches (src : Doc) (cursor : Nat) : List Hunk → Prop
  | [] => True
  | h :: hs =>
    ∃ i, i ∈ candidates src h.ctx cursor h.old ∧
      (∀ j ∈ candidates src h.ctx cursor h.old, i ≤ j) ∧ Matches src (i+1) hs

theorem patch_iff (src : Doc) (cursor : Nat) (hs : List Hunk) :
    (patch src cursor hs).isSome = true ↔ Matches src cursor hs := by
  induction hs generalizing cursor with
  | nil => simp [patch, Matches]
  | cons h hs ih =>
    rw [Matches]
    simp only [← and_assoc, ← first_iff]
    cases e : first src h.ctx cursor h.old with
    | none => simp [patch, e]
    | some i =>
      simp [patch, e, ← ih]
      cases patch src (i+1) hs <;> rfl

/-- Exactly the preconditions for a nonempty publication, not for task success. -/
def Ready (s : Snapshot) : Command → Prop
  | .claude h => ∃ i, i ∈ candidates s.doc h.ctx 0 h.old ∧
      ∀ j ∈ candidates s.doc h.ctx 0 h.old, j = i
  | .codex hs => hs ≠ [] ∧ Matches s.doc 0 hs
  | .row i tag _ => s.doc[i]? = some tag
  | .snapshot base i _ => base = s.doc ∧ i < s.doc.length
  | .strict base xs => s = base ∧ (BatchResolve.prepare base.doc xs).isSome = true
  | .batch base xs => s = base ∧ true ∈ Partial.mask base.doc 0 xs

theorem ready_iff (s : Snapshot) (q : Command) : (reply s q).wrote = true ↔ Ready s q := by
  change (execute s q).isSome = true ↔ _
  cases q with
  | claude h =>
    simp only [execute, write, put, Option.isSome_map, Ready, ← unique_iff]
    cases unique s.doc h.ctx h.old <;> simp
  | codex hs =>
    cases hs with
    | nil => simp [execute, Ready]
    | cons h hs => simp [execute, write, Ready, patch_iff]
  | row i tag v =>
    simp only [execute, write, put, Option.isSome_map, Ready, row, Option.map_id]
    split <;> simp_all
  | snapshot base i v =>
    by_cases e : base = s.doc <;> simp [execute, write, put, Ready, snapshot, position, e]
  | strict base xs =>
    by_cases e : s = base <;> simp [execute, publish, Ready, e]
  | batch base xs => exact Partial.publish_iff ..

theorem error_iff (s : Snapshot) (q : Command) :
    (reply s q).toolError = true ↔ ¬Ready s q := by
  rw [← ready_iff]; simp [Reply.toolError]

theorem item_iff (s base : Snapshot) (xs : BatchResolve.Request) (i : Nat) :
    (reply s (.batch base xs)).items[i]? = some true ↔
      s = base ∧ (Partial.mask base.doc 0 xs)[i]? = some true :=
  Partial.receipt_iff ..

/-- The same occurrence criterion applies to a one-hunk patch. -/
theorem singleton (s : Snapshot) (h : Hunk) :
    execute s (.codex [h]) = write s (put s.doc (first s.doc h.ctx 0 h.old) h.new) := by
  cases e : first s.doc h.ctx 0 h.old <;> simp [execute, patch, put, e]

/-- Reconstruct a published subset from the visible bits, never from all
requested edits. Only the original request and the previous view are inputs. -/
def reconstruct (v : Snapshot) (q : Command) (a : Reply) : Snapshot :=
  match q with
  | .batch base xs =>
    let done := (xs.zip a.items).filterMap fun (op, ok) => if ok then some op else none
    if a.wrote then after v (.strict base done) else v
  | _ => after v q

theorem reconstructed (s : Snapshot) (q : Command) :
    reconstruct s q (reply s q) = after s q := by
  cases q with
  | batch base xs =>
    by_cases h : (Partial.publish base s xs).isSome = true
    · simp only [reconstruct, reply, execute, h, Partial.receipt, if_true]
      rfl
    · have no := Option.not_isSome_iff_eq_none.mp h
      simp [reconstruct, reply, after, execute, no]
  | _ => rfl

end H32.Edit
